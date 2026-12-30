// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Vault filesystem hygiene: scoped ignore files.
//!
//! Contract:
//!
//! - Each managed tree owns one scoped `.gitignore`: `.nask/.gitignore`
//!   (`/index/`, `/index-trash-*/`, `/locks/`, `/schema.yaml`),
//!   `<docs>/.gitignore` (`.trash/`), and `<issues>/.gitignore`
//!   (`.trash/`, `**/.archive/trash.jsonl`). Positive-only patterns — no
//!   negations, so the parent-directory-exclusion class cannot bite.
//! - The repository-root `.gitignore` is NEVER written. `nask init`
//!   creates the scoped files; `doctor` reports `[GITIGNORE]` findings
//!   (missing file, missing section, stale section, legacy root section,
//!   outer exclusion); `doctor fix` reconciles (appending a missing
//!   section, replacing a stale one in place) and migrates legacy root
//!   sections — byte-identical removal only, edited sections are
//!   reported, not touched.
//! - Writes happen regardless of git work-tree detection (the files are
//!   inert outside a work tree) and only when the resolved tree exists;
//!   an ignore-reconcile step never creates trees.
//! - Bytes nask could not read are never overwritten: a scoped file that
//!   exists but cannot be read is skipped with a typed
//!   [`ScopedWrite::Unreadable`] outcome and reported as a non-fixable
//!   finding.
//! - `closed.jsonl` stays tracked; only `trash.jsonl` is ignored.
//! - A scoped file hidden by an outer exclusion (a parent-directory
//!   rule in a user-owned ignore file) is reported, never repaired.

use std::fs;
use std::path::PathBuf;

use crate::resources;
use crate::vault::{Vault, VaultError};

/// The shipped archive-ignore pattern for the issues tree: matches the
/// global `issues/.archive/trash.jsonl` and every per-project
/// `issues/<project>/.archive/trash.jsonl`, while never matching
/// `closed.jsonl`.
pub const TRASH_ARCHIVE_PATTERN: &str = "**/.archive/trash.jsonl";

/// One scoped ignore file nask manages: the resolved file path, the tree
/// it guards, and the shipped section bytes (marker first line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedIgnore {
    /// The resolved absolute path of the scoped `.gitignore` file.
    pub path: PathBuf,
    /// The managed tree the file guards (its parent directory).
    pub tree: PathBuf,
    /// The shipped section bytes; the first line is its marker.
    pub section: &'static str,
}

/// The scoped ignore files for a vault, at the resolved (env-aware)
/// trees. All three are returned; a caller decides per-tree whether the
/// tree exists.
#[must_use]
pub fn scoped_ignores(vault: &Vault) -> [ScopedIgnore; 3] {
    let nask_tree = vault.root.join(".nask");
    let docs_tree = vault.docs_dir();
    let issues_tree = vault.issues_dir();
    [
        ScopedIgnore {
            path: nask_tree.join(".gitignore"),
            tree: nask_tree,
            section: resources::SCOPED_NASK_GITIGNORE,
        },
        ScopedIgnore {
            path: docs_tree.join(".gitignore"),
            tree: docs_tree,
            section: resources::SCOPED_DOCS_GITIGNORE,
        },
        ScopedIgnore {
            path: issues_tree.join(".gitignore"),
            tree: issues_tree,
            section: resources::SCOPED_ISSUES_GITIGNORE,
        },
    ]
}

/// What happened to one scoped ignore file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedWrite {
    /// The file was absent and has been created.
    Created,
    /// The file existed without the nask section; the section was
    /// appended after one blank line (user bytes untouched).
    Appended,
    /// The nask section differed from the shipped section; the section
    /// block — the marker line through the last shipped-vocabulary line —
    /// was replaced in place with the shipped bytes (user bytes around
    /// the block untouched).
    Replaced,
    /// The shipped section was already present byte-identically — no-op.
    Unchanged,
    /// The resolved tree does not exist; nothing was written (trees are
    /// never created by the ignore writer).
    TreeMissing,
    /// The file exists but cannot be read (invalid UTF-8, permissions,
    /// other IO errors) — nothing was written; the payload carries the
    /// read error. Bytes nask could not read are never overwritten.
    Unreadable(String),
}

/// The per-file result of [`write_scoped_ignores`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedWriteNote {
    /// The scoped ignore file the note is about.
    pub path: PathBuf,
    /// What happened to it.
    pub outcome: ScopedWrite,
}

/// Ensure the scoped ignore files: create a missing file,
/// append the shipped section after one blank line to a file that exists
/// without the marker, replace a present section that differs from the
/// shipped section (surrounding user bytes untouched), and no-op when the
/// shipped section is already present byte-identically. Bytes nask could
/// not read are never overwritten: a file that exists but cannot be read
/// is skipped ([`ScopedWrite::Unreadable`]) and left untouched. Only
/// existing trees are written; a missing tree is skipped
/// ([`ScopedWrite::TreeMissing`]) — the writer never creates trees.
///
/// # Errors
///
/// [`VaultError::Io`] when a scoped file cannot be written. Read
/// failures are per-file outcomes ([`ScopedWrite::Unreadable`]), never
/// errors: one unreadable file must not abort the remaining targets.
pub fn write_scoped_ignores(vault: &Vault) -> Result<Vec<ScopedWriteNote>, VaultError> {
    let mut notes = Vec::new();
    for target in scoped_ignores(vault) {
        if !target.tree.is_dir() {
            notes.push(ScopedWriteNote {
                path: target.path,
                outcome: ScopedWrite::TreeMissing,
            });
            continue;
        }
        let existing = match fs::read_to_string(&target.path) {
            Ok(text) => text,
            // A missing file is the create case; every other read error
            // (invalid UTF-8, EACCES, EIO) must never be treated as
            // empty content — rewriting bytes nask could not read would
            // destroy user data.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                notes.push(ScopedWriteNote {
                    path: target.path,
                    outcome: ScopedWrite::Unreadable(error.to_string()),
                });
                continue;
            }
        };
        match nask_section_state(&existing, target.section) {
            NaskSectionState::Current => {
                notes.push(ScopedWriteNote {
                    path: target.path,
                    outcome: ScopedWrite::Unchanged,
                });
                continue;
            }
            NaskSectionState::Stale { start, end } => {
                let capacity = existing.len() - (end - start) + target.section.len();
                let mut text = String::with_capacity(capacity);
                text.push_str(&existing[..start]);
                text.push_str(target.section);
                text.push_str(&existing[end..]);
                crate::edit_batch::write_atomic(&target.path, &text)?;
                notes.push(ScopedWriteNote {
                    path: target.path,
                    outcome: ScopedWrite::Replaced,
                });
                continue;
            }
            NaskSectionState::Absent => {}
        }
        let was_empty = existing.is_empty();
        let mut text = existing;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        // One blank line between the user content (and any earlier
        // section) and the appended section.
        if !text.is_empty() && !text.ends_with("\n\n") {
            text.push('\n');
        }
        text.push_str(target.section);
        crate::edit_batch::write_atomic(&target.path, &text)?;
        notes.push(ScopedWriteNote {
            path: target.path,
            outcome: if was_empty {
                ScopedWrite::Created
            } else {
                ScopedWrite::Appended
            },
        });
    }
    Ok(notes)
}

/// The marker line (first line) of a shipped section.
fn section_marker(section: &str) -> &str {
    section.lines().next().unwrap_or_default()
}

/// The state of the nask section inside a scoped ignore file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NaskSectionState {
    /// No line equals the shipped section's marker.
    Absent,
    /// The section block is byte-identical to the shipped section.
    Current,
    /// The marker line is present and the section block differs from the
    /// shipped section; the range spans the marker line through the last
    /// line belonging to the shipped section's line set.
    Stale { start: usize, end: usize },
}

/// Locate the nask section in `text`: the marker line opens a block of
/// lines that belong to the shipped section (a trailing CR is ignored
/// for the membership test), ending at the first line that cannot belong
/// to the shipped section or at EOF. A user line appended directly after
/// the section ends the block and therefore survives a replacement. The
/// section is current when the block equals `section` byte-for-byte,
/// stale when a marker line is present and the block differs, and absent
/// otherwise.
fn nask_section_state(text: &str, section: &str) -> NaskSectionState {
    let Some(start) = section_offset(text, section) else {
        return NaskSectionState::Absent;
    };
    let mut end = start;
    for line in text[start..].split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if !section.lines().any(|shipped| shipped == body) {
            break;
        }
        end += line.len();
    }
    if &text[start..end] == section {
        NaskSectionState::Current
    } else {
        NaskSectionState::Stale { start, end }
    }
}

// ── legacy root-section migration ────────────────────────────────────

/// One legacy root `.gitignore` section older writers produced,
/// with the scoped index ([`scoped_ignores`] order) that must take over
/// its coverage before the section may be removed.
struct LegacySection {
    label: &'static str,
    section: &'static str,
    /// Whole pattern lines that identify the section even after the
    /// marker line itself was edited (report-only detection).
    signatures: &'static [&'static str],
    scoped: usize,
}

/// The two legacy sections, in the order the old writer appended them.
const LEGACY_SECTIONS: [LegacySection; 2] = [
    LegacySection {
        label: "vault config (.nask/*)",
        section: resources::VAULT_GITIGNORE_SECTION,
        signatures: &[".nask/*"],
        scoped: 0,
    },
    LegacySection {
        label: "archive (issues/.archive/trash.jsonl)",
        section: resources::ARCHIVE_GITIGNORE_SECTION,
        signatures: &[
            "issues/.archive/trash.jsonl",
            "/issues/.archive/trash.jsonl",
        ],
        scoped: 2,
    },
];

/// The byte-identity state of one legacy root section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacySectionState {
    /// Neither the marker line nor a shipped signature pattern is present.
    Absent,
    /// The marker is present and the section body is byte-identical to
    /// the shipped resource (migratable).
    Identical,
    /// A remnant is present but not byte-identical — a marker with an
    /// edited body, or an edited marker with a surviving shipped pattern
    /// line. Reported, never touched.
    Edited,
}

/// The outcome of migrating one legacy root section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// The section was not present.
    Absent,
    /// The section was byte-identical and has been removed.
    Removed,
    /// The section was edited — reported, never touched.
    EditedKept,
    /// The section was byte-identical, but the scoped file that must
    /// take over its coverage was absent — left in place.
    CoverageMissing,
}

/// One legacy root section's migration result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationNote {
    /// The section's marker line.
    pub marker: &'static str,
    /// What the section covered (for report lines).
    pub label: &'static str,
    /// What happened to it.
    pub outcome: MigrationOutcome,
}

/// Migrate byte-identical legacy root sections out of the
/// repository-root `.gitignore`. Only sections whose
/// full body is byte-identical to the shipped resource are removed;
/// edited remnants — a marker with an edited body, or an edited marker
/// with a surviving shipped pattern line — are reported and left
/// untouched, and a section whose scoped file has not been written yet
/// is held back (call [`write_scoped_ignores`] first). The file is
/// written only when a section was actually removed.
///
/// # Errors
///
/// [`VaultError::Io`] when the root `.gitignore` cannot be read or
/// written.
pub fn migrate_legacy_root_sections(vault: &Vault) -> Result<Vec<MigrationNote>, VaultError> {
    let root_ignore = vault.root.join(".gitignore");
    let original = match fs::read_to_string(&root_ignore) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LEGACY_SECTIONS
                .iter()
                .map(|legacy| MigrationNote {
                    marker: section_marker(legacy.section),
                    label: legacy.label,
                    outcome: MigrationOutcome::Absent,
                })
                .collect());
        }
        Err(error) => return Err(error.into()),
    };
    let targets = scoped_ignores(vault);
    let mut text = original.clone();
    let mut notes = Vec::new();
    for legacy in &LEGACY_SECTIONS {
        let outcome = match section_state(&text, legacy) {
            LegacySectionState::Absent => MigrationOutcome::Absent,
            LegacySectionState::Edited => MigrationOutcome::EditedKept,
            LegacySectionState::Identical => {
                if targets[legacy.scoped].path.is_file() {
                    text = remove_section(&text, legacy.section);
                    MigrationOutcome::Removed
                } else {
                    MigrationOutcome::CoverageMissing
                }
            }
        };
        notes.push(MigrationNote {
            marker: section_marker(legacy.section),
            label: legacy.label,
            outcome,
        });
    }
    if text != original {
        crate::edit_batch::write_atomic(&root_ignore, &text)?;
    }
    Ok(notes)
}

/// The byte-identity state of `legacy` inside `text`: byte-identical at
/// the marker line (migratable), a non-identical remnant recognized by
/// the marker line or by a surviving shipped signature pattern (report
/// only), or absent. A CRLF marker line is recognized but its body then
/// differs from the LF shipped resource — reported, never touched.
fn section_state(text: &str, legacy: &LegacySection) -> LegacySectionState {
    if let Some(offset) = section_offset(text, legacy.section) {
        return if text[offset..].starts_with(legacy.section) {
            LegacySectionState::Identical
        } else {
            LegacySectionState::Edited
        };
    }
    // The marker line itself may have been edited: a surviving shipped
    // pattern line still identifies the remnant.
    if legacy
        .signatures
        .iter()
        .any(|signature| has_signature_line(text, signature))
    {
        return LegacySectionState::Edited;
    }
    LegacySectionState::Absent
}

/// Whether `text` carries a whole line equal to a shipped signature
/// pattern (surrounding whitespace ignored).
fn has_signature_line(text: &str, signature: &str) -> bool {
    text.lines().any(|line| line.trim() == signature)
}

/// The byte offset of the line matching the shipped `section`'s marker,
/// or `None` when no such whole line exists.
fn section_offset(text: &str, section: &str) -> Option<usize> {
    let marker = section_marker(section);
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n').trim_end_matches('\r');
        if body == marker {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Remove the exact `section` bytes at the marker line, plus one
/// adjacent blank-line separator so the surrounding content keeps its
/// shape (and the file never gains or loses a blank line it did not
/// have). A no-op when the section is not byte-identical at the marker.
fn remove_section(text: &str, section: &str) -> String {
    let Some(offset) = section_offset(text, section) else {
        return text.to_string();
    };
    if !text[offset..].starts_with(section) {
        return text.to_string();
    }
    let pre = &text[..offset];
    let post = &text[offset + section.len()..];
    let mut out = String::with_capacity(text.len() - section.len());
    if pre.ends_with("\n\n") {
        // Drop the separator that preceded the section.
        out.push_str(&pre[..pre.len() - 1]);
        out.push_str(post);
    } else if let Some(rest) = post.strip_prefix('\n') {
        // Section at the file start: drop its following separator.
        out.push_str(pre);
        out.push_str(rest);
    } else {
        out.push_str(pre);
        out.push_str(post);
    }
    out
}

// ── `[GITIGNORE]` findings (report side) ─────────────────────────────

/// One `[GITIGNORE]` doctor finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HygieneFinding {
    /// The file the finding is about (a scoped ignore file or the
    /// repository-root `.gitignore`).
    pub path: PathBuf,
    /// Human-readable detail, printed after the `[GITIGNORE]` tag.
    pub detail: String,
    /// Whether `doctor --fix` can repair it. Report-only findings
    /// (edited legacy sections, parent-exclusion hides) are never
    /// rewritten.
    pub fixable: bool,
}

/// Inspect the vault's ignore-file hygiene: missing scoped files, missing
/// or stale scoped sections (fixable), legacy root sections
/// (byte-identical → fixable, edited → report-only), and scoped files
/// hidden by an outer exclusion (report-only; the parent ignore file is
/// user-owned). The git probe is best-effort: a missing git binary or a
/// tree outside any repository yields no hide findings.
///
/// # Errors
///
/// [`VaultError::Io`] when a checked file exists but cannot be read.
pub fn findings(vault: &Vault) -> Result<Vec<HygieneFinding>, VaultError> {
    let mut findings = Vec::new();
    for target in scoped_ignores(vault) {
        if !target.tree.is_dir() {
            continue;
        }
        match fs::read_to_string(&target.path) {
            Ok(text) => match nask_section_state(&text, target.section) {
                NaskSectionState::Current => {}
                NaskSectionState::Absent => findings.push(HygieneFinding {
                    path: target.path,
                    detail: "scoped ignore file lacks the nask section — run \
                             nask vault doctor fix to append it"
                        .to_string(),
                    fixable: true,
                }),
                NaskSectionState::Stale { .. } => findings.push(HygieneFinding {
                    path: target.path,
                    detail: "scoped ignore file's nask section differs from the \
                             shipped section — run nask vault doctor fix to replace it"
                        .to_string(),
                    fixable: true,
                }),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                findings.push(HygieneFinding {
                    path: target.path,
                    detail: "missing scoped ignore file — run nask vault doctor fix \
                             to write it"
                        .to_string(),
                    fixable: true,
                });
            }
            Err(error) => findings.push(HygieneFinding {
                path: target.path,
                detail: format!("cannot be read ({error})"),
                fixable: false,
            }),
        }
    }

    let root_ignore = vault.root.join(".gitignore");
    if let Some(text) = read_optional(&root_ignore)? {
        for legacy in &LEGACY_SECTIONS {
            let (detail, fixable) = match section_state(&text, legacy) {
                LegacySectionState::Absent => continue,
                LegacySectionState::Identical => (
                    format!(
                        "legacy root section ({}) is byte-identical to the shipped \
                         resource — run nask vault doctor fix to migrate it",
                        legacy.label
                    ),
                    true,
                ),
                LegacySectionState::Edited => (
                    format!(
                        "legacy root section ({}) is edited — left untouched; \
                         review and remove it manually",
                        legacy.label
                    ),
                    false,
                ),
            };
            findings.push(HygieneFinding {
                path: root_ignore.clone(),
                detail,
                fixable,
            });
        }
    }

    findings.extend(parent_exclusion_findings(vault));
    Ok(findings)
}

/// Read a file, mapping a missing file to `None` (an absent root
/// `.gitignore` is not a finding).
fn read_optional(path: &std::path::Path) -> Result<Option<String>, VaultError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Report-only guard (INI-7): a scoped file hidden by an outer exclusion
/// (a parent-directory rule in a user-owned ignore file) can never be
/// tracked. The guard asks git for the verdict — the only ground truth —
/// and skips silently when git is unavailable or the tree is not inside
/// a repository.
fn parent_exclusion_findings(vault: &Vault) -> Vec<HygieneFinding> {
    let mut findings = Vec::new();
    for target in scoped_ignores(vault) {
        if !target.tree.is_dir() || git_ignored(&target.tree, ".gitignore") != Some(true) {
            continue;
        }
        let source = git_ignore_source(&target.tree, ".gitignore")
            .unwrap_or_else(|| "an outer ignore rule".to_string());
        findings.push(HygieneFinding {
            path: target.path,
            detail: format!(
                "hidden by an outer exclusion ({source}) — the parent ignore file \
                 is user-owned; remove or adjust that rule so this file can be \
                 tracked"
            ),
            fixable: false,
        });
    }
    findings
}

/// `git check-ignore -q` in `cwd`: `Some(true)` = ignored, `Some(false)`
/// = not ignored, `None` = git unavailable or no repository here.
pub(crate) fn git_ignored(cwd: &std::path::Path, relative: &str) -> Option<bool> {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["check-ignore", "-q", "--", relative])
        .output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// The `source:line:pattern` verdict from `git check-ignore -v` (naming
/// the offending ignore file and pattern), when git reports one. The
/// line's trailing pathname (after the tab) is dropped — the finding
/// already names the affected path.
pub(crate) fn git_ignore_source(cwd: &std::path::Path, relative: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["check-ignore", "-v", "--", relative])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.lines().next().map(|line| {
        let rule = line.split('\t').next().unwrap_or(line);
        rule.trim().to_string()
    })
}
