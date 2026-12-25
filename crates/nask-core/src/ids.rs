// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Id generation shared by issues and docs: full-digest base36 ids,
//! collision check-and-retry at create, and a fixed 6-char width.
//!
//! Background: reading only the first four digest bytes (a u32
//! truncation) caps the effective id space at 2^32 regardless of id
//! length, and a create path that never checks whether an id is already in
//! use lets two issues sharing an id silently clobber each other at
//! scale (measured: 2,982 collisions at 100k issues with 4-char
//! base36). This module reads the full 128-bit digest, always generates
//! 6-char base36 ids (36^6 ≈ 2.18e9 — collision-safe at 100k/1M when
//! combined with check-and-retry), and re-derives the id on collision
//! rather than writing over an existing file.
//!
//! Same-second bursts are covered by per-create entropy: callers mix
//! [`fresh_salt`] into their seed, so sequential same-title creates get
//! DISTINCT candidate pools (a constant seed within one second would give
//! every create the same candidate list, exhausting the retry budget by
//! the 9th create).
//!
//! # Width policy (fixed, no config key)
//!
//! Every id is [`DEFAULT_ID_LENGTH`] chars — there is no width
//! auto-detection and no `id_length` config key. A vault whose
//! `nask.yaml` still carries an `id_length` key errors loudly at
//! create time (strict-config convention; see
//! [`generate_unique_id`]).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::vault::Vault;

/// Default id width for every vault: 6 base36 chars (36^6 ≈ 2.18e9 —
/// collision-safe at 100k/1M issues with check-and-retry).
pub const DEFAULT_ID_LENGTH: usize = 6;

/// Collision-free generation gives up after this many re-derivations.
pub const MAX_ID_ATTEMPTS: usize = 8;

/// Per-create seed entropy: a process-wide counter mixed with the current
/// nanosecond timestamp and process id. Callers mix it into their seed
/// (`{seed}:{salt}`), so same-second same-title creates get distinct
/// candidate pools even when each create runs in a fresh CLI process.
#[must_use]
pub fn fresh_salt() -> u64 {
    static SALT: AtomicU64 = AtomicU64::new(0);
    let counter = SALT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let timestamp = u64::try_from(nanos).unwrap_or(u64::MAX);
    timestamp.rotate_left(17) ^ u64::from(std::process::id()).rotate_left(31) ^ counter
}

/// The widest base36 width a u128 digest drives at full resolution
/// (36^24 < 2^128 < 36^25). Detection clamps to this so foreign file
/// stems cannot force an overflowing width.
const MAX_BASE36_WIDTH: usize = 24;

/// Errors from id generation and vault scanning.
#[derive(Debug, Error)]
pub enum IdsError {
    /// The vault could not be scanned (unreadable directory or file).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// An archive file could not be read. The archive is the id ledger, so
    /// the file is named: a scan that skipped it would miss every closed
    /// id it holds.
    #[error("cannot read archive file {path}: {source}")]
    ArchiveRead {
        /// The unreadable archive file.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// No collision-free id could be derived within [`MAX_ID_ATTEMPTS`].
    #[error("could not generate a collision-free id after {0} attempts")]
    Exhausted(usize),
    /// The vault config carries a rejected key (the old `id_length`).
    #[error("config error: {0}")]
    Config(String),
}

/// Generate `PREFIX-<width base36 chars>` from the full 128-bit sha256
/// digest of `seed`. `width` is clamped to `MAX_BASE36_WIDTH` so the
/// modulo space stays fully resolved.
#[must_use]
pub fn generate_id(prefix: &str, seed: &str, width: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    let mut n_bytes = [0u8; 16];
    n_bytes.copy_from_slice(&digest[..16]);
    let n = u128::from_be_bytes(n_bytes);
    let width = width.min(MAX_BASE36_WIDTH);
    let mut space = 1u128;
    for _ in 0..width {
        space *= 36;
    }
    format!("{prefix}-{}", base36_u128(n % space, width))
}

/// Encode `n` in base36, zero-padded to `width` characters.
fn base36_u128(mut n: u128, width: usize) -> String {
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut digits = Vec::with_capacity(width);
    loop {
        // `n % 36 < 36` always fits in u8; the fallback is unreachable.
        digits.push(CHARS[u8::try_from(n % 36).unwrap_or_default() as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    while digits.len() < width {
        digits.push(b'0');
    }
    digits.iter().rev().map(|&b| b as char).collect()
}

/// Every id in the vault: the **frontmatter id** and the file stem of
/// every live issue across all status subdirectories, ids from archive
/// records under `issues/.archive/` (jsonl lines carrying an `id` field,
/// plus markdown frontmatter) when present, and doc frontmatter ids under
/// `docs/`. Trash (`issues/.trash/`, `docs/.trash/`) is excluded
/// everywhere.
///
/// # Why an issue contributes its `id`, not only its stem
///
/// An issue file is `<id>-<slug>.md`, so its stem is the id *plus a slug*
/// and never equals the id. Checking stems alone therefore leaves every
/// live issue id out of the uniqueness set, and a generator that only
/// looks here can hand a document — or a second issue — an id a live
/// issue already holds. The identity of both namespaces is the
/// frontmatter `id` field; the stem is an *address*, so it stays in the
/// set too. Both directions of the check are the same call, so this one
/// collector is the whole guarantee.
///
/// The check is deliberately best-effort over live *content*: a document
/// or issue file that fails to parse, or that cannot be read at all,
/// carries no id this scan can see, and `doctor` names it. One unreadable
/// content entry therefore never aborts a mint — a dangling symlink or a
/// binary file under the content trees blocks no create.
///
/// The archive is the exception: it is the id ledger, every closed id
/// lives only there, and the live/archive pair is the hydrated state the
/// duplicate check cannot compare. An unreadable archive file is
/// therefore a loud [`IdsError::ArchiveRead`] naming it, so a mint never
/// runs on an identity set that is silently incomplete.
///
/// # Errors
///
/// [`IdsError::Io`] when the vault cannot be scanned, and
/// [`IdsError::ArchiveRead`] when an archive file cannot be read.
pub fn existing_ids(vault: &Vault) -> Result<HashSet<String>, IdsError> {
    let mut ids = HashSet::new();
    collect_issue_ids(vault, &vault.issues_dir(), &mut ids)?;
    collect_archive_ids(vault, &vault.issues_dir().join(".archive"), &mut ids)?;
    collect_doc_ids(vault, &vault.docs_dir(), &mut ids)?;
    Ok(ids)
}

/// Collect, for every `*.md` under `dir`, both the file stem and the
/// frontmatter `id`. One read per issue: the id lives in the file, and
/// the stem alone is not an identity (see [`existing_ids`]). The shared
/// content walk decides which files count, so the id scan and the graph,
/// index and listing walks never disagree about what exists.
fn collect_issue_ids(vault: &Vault, dir: &Path, out: &mut HashSet<String>) -> Result<(), IdsError> {
    for path in
        crate::walk::collect_markdown(vault, dir).map_err(crate::walk::WalkError::into_io)?
    {
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            out.insert(stem.to_string());
        }
        if let Some(text) = read_scannable(&path)
            && let Some(id) = frontmatter_id(&text)
        {
            out.insert(id);
        }
    }
    Ok(())
}

/// Collect the frontmatter `id:` of every `*.md` under `dir`, through the
/// shared content walk. A file that cannot be read is skipped exactly like
/// one that fails to parse: it contributes no id this scan can see, and
/// one unreadable entry must never abort every mint in the vault.
fn collect_doc_ids(vault: &Vault, dir: &Path, out: &mut HashSet<String>) -> Result<(), IdsError> {
    for path in
        crate::walk::collect_markdown(vault, dir).map_err(crate::walk::WalkError::into_io)?
    {
        if let Some(text) = read_scannable(&path)
            && let Some(id) = frontmatter_id(&text)
        {
            out.insert(id);
        }
    }
    Ok(())
}

/// Read one live content file for the id scan; `None` when it cannot be
/// read. The scan is best-effort over live content (see [`existing_ids`]),
/// so an unreadable document or issue carries no id this scan can see.
fn read_scannable(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// Read one archive file, naming it on failure: the archive is the id
/// ledger, so an unreadable file stops the scan loudly rather than
/// dropping every closed id it holds from the uniqueness set.
fn read_archive_file(vault: &Vault, path: &Path) -> Result<String, IdsError> {
    fs::read_to_string(path).map_err(|source| IdsError::ArchiveRead {
        path: PathBuf::from(crate::graph::vault_relative_path(vault, path)),
        source,
    })
}

/// Collect ids from archive records under `issues/.archive/` (when
/// present): the `id` field of every jsonl line, plus frontmatter
/// ids of markdown files. A malformed line is skipped — it carries no id,
/// and doctor reports it — but an unreadable file is a loud error naming
/// it: one skipped archive file would remove every closed id it holds
/// from the uniqueness set.
fn collect_archive_ids(
    vault: &Vault,
    archive: &Path,
    out: &mut HashSet<String>,
) -> Result<(), IdsError> {
    if !archive.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(archive)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("jsonl") => {
                let text = read_archive_file(vault, &path)?;
                for line in text.lines() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Ok(record) = serde_json::from_str::<serde_json::Value>(line)
                        && let Some(id) = record.get("id").and_then(serde_json::Value::as_str)
                    {
                        out.insert(id.to_string());
                    }
                }
            }
            Some("md") => {
                if let Some(id) = frontmatter_id(&read_archive_file(vault, &path)?) {
                    out.insert(id);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Extract the `id:` scalar from a document's frontmatter block.
fn frontmatter_id(text: &str) -> Option<String> {
    let doc = crate::parse::Document::parse(text).ok()?;
    frontmatter_id_of(&doc)
}

/// Extract the `id:` scalar from an already-parsed document — the entry
/// point for callers that hold the document (doctor's walk) and must not
/// pay a second read.
pub(crate) fn frontmatter_id_of(doc: &crate::parse::Document) -> Option<String> {
    doc.frontmatter
        .as_ref()?
        .get(serde_yaml::Value::String("id".to_string()))
        .and_then(serde_yaml::Value::as_str)
        .map(str::to_string)
}

/// Generate an id that is not already in use by any issue, doc, or
/// archive record in the vault: derive from `seed` and, on collision,
/// re-derive with an attempt counter mixed into the seed. Errors after
/// [`MAX_ID_ATTEMPTS`]. Every id is [`DEFAULT_ID_LENGTH`] chars.
///
/// Callers mix [`fresh_salt`] into their seed so same-second same-title
/// creates get distinct candidate pools (the retry loop alone covers
/// collisions within one create, not a constant pool shared across
/// creates). Known limitation: the existence check is a scan-then-write,
/// so two *concurrent* creates could still pick the same id (nask is a
/// single-user local tool; the sequential case is the one observed in
/// practice).
///
/// # Errors
///
/// - [`IdsError::Config`] when `.nask/nask.yaml` carries an
///   `id_length` key (the width is fixed; the key errors loudly).
/// - [`IdsError::Io`] when the vault cannot be scanned.
/// - [`IdsError::Exhausted`] when no collision-free id could be derived.
pub fn generate_unique_id(vault: &Vault, seed: &str) -> Result<String, IdsError> {
    reject_id_length_config(vault)?;
    let existing = existing_ids(vault)?;
    for attempt in 0..MAX_ID_ATTEMPTS {
        let candidate = generate_id(
            &vault.prefix,
            &format!("{seed}:{attempt}"),
            DEFAULT_ID_LENGTH,
        );
        if !existing.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(IdsError::Exhausted(MAX_ID_ATTEMPTS))
}

/// Reject the old `id_length` top-level key in `.nask/nask.yaml`
/// loudly (strict-config convention: unknown/removed config errors
/// rather than being silently ignored). Any other config content is
/// untouched.
fn reject_id_length_config(vault: &Vault) -> Result<(), IdsError> {
    let nask_yaml = vault.root.join(".nask").join("nask.yaml");
    let text = fs::read_to_string(nask_yaml).unwrap_or_default();
    reject_id_length_text(&text)
}

/// The text-based `id_length` rejection: the candidate
/// validator runs this on the proposed config so a file the id generator
/// would refuse can never be written or reported clean.
///
/// # Errors
///
/// [`IdsError::Config`] when the text carries the rejected key.
pub(crate) fn reject_id_length_text(text: &str) -> Result<(), IdsError> {
    let Ok(mapping): Result<serde_yaml::Mapping, _> = serde_yaml::from_str(text) else {
        return Ok(());
    };
    let Some(value) = mapping.get(serde_yaml::Value::String("id_length".to_string())) else {
        return Ok(());
    };
    Err(IdsError::Config(format!(
        "unknown key \"id_length\" in .nask/nask.yaml (ids are always {DEFAULT_ID_LENGTH} chars; remove the key, found: {})",
        serde_yaml::to_string(value).unwrap_or_default().trim()
    )))
}

// ── Slug derivation ───────────────────────────────────────────────────

/// Maximum length of a derived slug (chars, before trimming trailing
/// hyphens).
pub const MAX_SLUG_LENGTH: usize = 60;

/// Derive a stable, kebab-case slug from a title.
///
/// Rules:
/// - Lowercase.
/// - Replace every non-ASCII-alphanumeric character with a hyphen.
/// - Collapse consecutive hyphens.
/// - Strip leading and trailing hyphens.
/// - Truncate to [`MAX_SLUG_LENGTH`] chars, then trim any trailing hyphen
///   created by the truncation.
/// - Guard a stem that folds to a Windows-reserved device name (`con`,
///   `prn`, `aux`, `nul`, `com1`–`com9`, `lpt1`–`lpt9`) with a `-file`
///   suffix — such a stem cannot exist as a file name on
///   Windows, extension or not.
/// - An empty result (all-non-alphanumeric or empty title) stays empty.
///
/// The slug is derived ONCE at issue creation and never changes when
/// the title is edited — the filename ID prefix guarantees stable
/// resolution; the slug is a cosmetic hint.
#[must_use]
pub fn slugify(title: &str) -> String {
    if title.is_empty() {
        return String::new();
    }
    let mut slug = String::with_capacity(title.len());
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else {
            slug.push('-');
        }
    }
    // Collapse consecutive hyphens
    let mut collapsed = String::with_capacity(slug.len());
    let mut last_hyphen = false;
    for c in slug.chars() {
        if c == '-' {
            if !last_hyphen && !collapsed.is_empty() {
                collapsed.push('-');
                last_hyphen = true;
            }
        } else {
            collapsed.push(c);
            last_hyphen = false;
        }
    }
    // Strip trailing hyphens
    while collapsed.ends_with('-') {
        collapsed.pop();
    }
    // Truncate
    if collapsed.len() > MAX_SLUG_LENGTH {
        collapsed.truncate(MAX_SLUG_LENGTH);
        while collapsed.ends_with('-') {
            collapsed.pop();
        }
    }
    guard_device_name(collapsed)
}

/// The suffix a guarded stem gains when it would otherwise be a
/// Windows-reserved device name.
const DEVICE_NAME_SUFFIX: &str = "-file";

/// Guard a derived stem against the Windows-reserved device names
/// A stem that folds to one case-insensitively gains
/// the `-file` suffix. Windows reserves these names even when an
/// extension follows immediately (`NUL.md` ≡ `NUL`), and the slug grammar
/// admits no dots, so the guard belongs at the stem.
#[must_use]
pub(crate) fn guard_device_name(stem: String) -> String {
    let folded = stem.to_ascii_lowercase();
    let reserved = matches!(folded.as_str(), "con" | "prn" | "aux" | "nul")
        || (folded.len() == 4
            && (folded.starts_with("com") || folded.starts_with("lpt"))
            && matches!(folded.as_bytes()[3], b'1'..=b'9'));
    if reserved {
        let mut guarded = stem;
        guarded.push_str(DEVICE_NAME_SUFFIX);
        return guarded;
    }
    stem
}

/// Result of checking whether a slug is unique within a status directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlugCheck {
    /// Whether the slug is unique for the given id within the directory.
    pub is_unique: bool,
    /// When `is_unique` is false, the ID of the existing file that
    /// already uses this slug (the ID prefix of the filename stem).
    pub existing_id: Option<String>,
}

/// Check whether `slug` is unique within `status_dir`: a file whose stem
/// starts with `<prefix>-<6-base36>-<slug>` already exists in that
/// directory with a different ID prefix. When `our_id` matches the
/// existing file's ID, it is not a collision (the issue is moving within
/// its own status dir, or the create already holds the lock).
///
/// # Errors
///
/// [`IdsError::Io`] when the directory cannot be read.
pub fn check_slug_unique(
    status_dir: &Path,
    slug: &str,
    our_id: &str,
) -> Result<SlugCheck, IdsError> {
    if slug.is_empty() || !status_dir.is_dir() {
        return Ok(SlugCheck {
            is_unique: true,
            existing_id: None,
        });
    }
    let target = format!("-{slug}");
    for entry in fs::read_dir(status_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && stem.ends_with(&target)
        {
            // Extract the ID prefix: `<PREFIX>-<6-base36>` from the stem
            let existing_id = stem.strip_suffix(&target).unwrap_or(stem).to_string();
            if existing_id != our_id {
                return Ok(SlugCheck {
                    is_unique: false,
                    existing_id: Some(existing_id),
                });
            }
        }
    }
    Ok(SlugCheck {
        is_unique: true,
        existing_id: None,
    })
}

/// Build the canonical issue filename: `<id>-<slug>.md`. When `slug` is
/// empty, falls back to `<id>.md`.
#[must_use]
pub fn issue_filename(id: &str, slug: &str) -> String {
    if slug.is_empty() {
        format!("{id}.md")
    } else {
        format!("{id}-{slug}.md")
    }
}
