// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! JSONL append-archive for compacted issues (closed/trash).
//!
//! Closed issues compact on close into `issues/.archive/closed.jsonl`
//! (one record per line), and deleted issues compact into
//! `issues/.archive/trash.jsonl`. Each append is a one-line git diff; the
//! log is append-only by construction (the FSM forbids editing a closed
//! record — the only way a record changes is reopen (back to markdown)
//! then re-close).
//!
//! # Record shape (schema-versioned snapshot/delta vocabulary)
//!
//! Every v3 line carries a `kind` discriminator as its first key:
//! - **snapshot** `S` — the serde JSON of [`crate::issue::Issue`] (which
//!   does not carry a `content_hash` field — md-file integrity is
//!   git-native) written by close, re-open-re-close, body edits
//!   (re-snapshot), and trash. Legacy v2 lines WITHOUT the key deserialize
//!   as snapshots — zero migration.
//! - **delta** `D` — a small post-close mutation ([`DeltaRecord`] /
//!   [`DeltaAction`]: `comment_add`, `comment_update`, `subtask_set`,
//!   `history_append`, `labels`, `priority`, `related_add`,
//!   `related_remove`, `supersedes_add`, `supersedes_remove`,
//!   `status_event`) folded onto the last snapshot of the same id in line
//!   order ([`read_archived`] and friends). A delta before any snapshot is
//!   an orphan — skipped by reads, flagged by doctor
//!   ([`ArchiveFindingKind::OrphanDelta`]).
//!
//! Every record carries a `content_hash` key appended by [`archive_line`]
//! / [`delta_line`]: the sha256 of the canonical line (the same JSON
//! without the marker — hash-without-hash). The marker is
//! write-side-only: no read path verifies it. The record's `status`
//! field is authoritative.
//!
//! # Nothing is evicted
//!
//! No configuration can delete an archived record and no issue leaves the
//! working tree for a size or age reason: there is no markdown-count cap
//! and no retention bound. Compaction removes superseded lines only — it
//! never drops an effective record, and a seal changes no record at all
//! ([`compact_closed_log`]). Superseded `archive:` keys are refused at
//! config load rather than accepted and ignored.
//!
//! # The per-file byte bound
//!
//! Rotation bounds each closed-log FILE, never the archive's contents:
//! `archive.segment.max_bytes` (default [`DEFAULT_SEGMENT_MAX_BYTES`]; `0`
//! disables rotation entirely) is held by the append seam itself, so a
//! write that would take `closed.jsonl` past it first seals the oldest
//! whole lines into ordered `closed-<YYYY>-<MM>-<NNN>.jsonl` segments
//! ([`seal_log`], [`SealReport`]). A log is therefore a SET of files in
//! one fold order (segments ascending, then the current), never a single
//! file. A record larger than the bound cannot be split: it is isolated in
//! a fresh current file and reported ([`ArchiveFindingKind::SegmentOverflow`]).
//! A log that ARRIVED over the bound (a migrated vault, a lowered bound) is
//! repaired by `doctor fix --only archive`, which seals the current file;
//! the same command evaluates the shared trigger — structural findings, a
//! set-scoped dirty ratio, superseded lines, or any file over the bound —
//! so its report and its repair cannot drift ([`archive_state`],
//! [`compact_closed_log`]).
//!
//! # Compaction rules (config-driven)
//!
//! Every policy decision lives in the `archive:` block of `nask.yaml` —
//! there is no hardcoded status vocabulary here:
//!
//! - Status-based compaction: issues whose status is in
//!   `archive.archive_statuses` (default `[closed]`) compact on write:
//!   append the record and remove the markdown file. Removing a status
//!   from the list keeps its issues as markdown.
//! - Hydration: `archive.hydrate_statuses` (default: the active
//!   machine's reachable statuses) decides which statuses may
//!   materialize to a markdown file on edit
//!   ([`crate::issue::materialize_issue`]).
//! - Trash: `delete_issue` appends to `trash.jsonl` and removes the
//!   file; trash is not git-tracked.
//!
//! A missing `archive:` key is not a static default: the defaults DERIVE
//! from the vault's active status machine at load
//! ([`ArchiveConfig::for_machine`]), and `nask init
//! --write-full` writes that derived block into `nask.yaml`. Explicit
//! `archive:` keys always win over the derived defaults.
//!
//! The operator verb [`archive_closed_issues`] (`nask issue archive`) is
//! the same compaction applied to CLOSED markdown files that predate the
//! current policy (e.g. migrated issues): it only ever touches closed
//! issues, refuses anything else loudly, and writes the identical record
//! shape the close seam writes — so archived issues stay restorable via
//! the existing reopen materialization.
//!
//! The operator hydrate verb [`hydrate_issues`] (`nask vault archive
//! hydrate`) materializes the effective fold of chosen archived ids back
//! to markdown from the PARSED RECORD (never the rendered markdown, so
//! `slug`, comments, history, linked commits, and passthrough fields
//! survive verbatim). It refuses a live-file collision, obeys
//! `archive.hydrate_statuses` (with an explicit `force` override), and
//! leaves the record untouched — the live file shadows it ("markdown
//! wins" on read).
//!
//! # Reads
//!
//! [`read_archived`] searches the archive by id with last-line-wins
//! semantics (trash before closed — the most recent event wins).
//! Corrupt lines are skipped on read (doctor flags them); the archive is
//! never the sole source of truth for a live issue (markdown wins).
//!
//! The read-only operator surfaces report over the same fold:
//! [`list_archive_records`] (effective rows with fold counts and shadow
//! markers), [`inspect_archived`] (one id's line-by-line provenance,
//! digest, and shadow state), and [`verify_archives`] (the integrity
//! report: recomputed `content_hash` values, generation counts, orphan
//! deltas, duplicate chains, cross-log ids, and per-log dirty ratios).
//! None of them writes: corruption findings are reported, never
//! repaired.
//!
//! # Atomic writes
//!
//! Every archive write — close compaction, trash, and the direct-JSON
//! record mutations below — goes through validated-temp-plus-rename:
//! the full rewritten log lands in a temp file in the same directory and
//! is atomically renamed over the log. A failed or crashed write can
//! never leave a partial record, the log is never silently truncated,
//! and a corrupt pre-existing line is rejected loudly instead of being
//! silently dropped (the rewritten log is valid JSONL by construction).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::issue::{ALL_STATUSES, Issue, IssueError, IssueStatus, Priority};
use crate::vault::Vault;
use crate::workflow::StatusMachine;

/// Archive storage format. Only `jsonl` is implemented (JSON Lines,
/// jsonlines.org); the config value is validated so a typo fails loudly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArchiveFormat {
    /// JSON Lines (jsonlines.org): one issue record per line.
    #[default]
    Jsonl,
}

impl fmt::Display for ArchiveFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Jsonl => f.write_str("jsonl"),
        }
    }
}

impl ArchiveFormat {
    fn parse(text: &str) -> Result<Self, ArchiveError> {
        match text {
            "jsonl" => Ok(Self::Jsonl),
            other => Err(ArchiveError::Config(format!(
                "unknown archive format {other:?} (expected jsonl)"
            ))),
        }
    }
}

/// The `archive:` block of nask.yaml. Every policy decision — which
/// statuses compact on write, which may hydrate to markdown on edit — is
/// config data, not code.
///
/// `PartialEq` only (not `Eq`): `compact_dirty_ratio` is a float.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::module_name_repetitions)]
pub struct ArchiveConfig {
    /// Storage format for the append logs (`jsonl`).
    pub format: ArchiveFormat,
    /// Statuses that compact on write (default: `[closed]`).
    pub archive_statuses: Vec<IssueStatus>,
    /// Statuses that may materialize to a markdown file on edit
    /// (default: every status the machine can hold).
    pub hydrate_statuses: Vec<IssueStatus>,
    /// The auto dirty-ratio compaction trigger (the Kafka
    /// `min.cleanable.dirty.ratio` analogue). `None` = auto compaction OFF
    /// — manual + doctor-hygiene are the only triggers until a measured
    /// archive exceeds ~50k lines.
    pub compact_dirty_ratio: Option<f64>,
    /// The maximum size in bytes of any single closed-log file
    /// (`archive.segment.max_bytes`). A write that would take the current
    /// file past it seals whole lines into ordered segments first. `0`
    /// disables rotation entirely: one file, no segment ever created.
    /// Non-zero values have a [`MIN_SEGMENT_MAX_BYTES`] floor.
    pub segment_max_bytes: u64,
}

/// The default `archive.segment.max_bytes`: 5 MiB.
///
/// The bound is chosen for **renderability, not for a server limit**. A
/// closed-log file has to keep opening in an editor with syntax
/// highlighting and keep rendering as a reviewable diff in a git host's
/// pull-request view; a size chosen to sit just under a server-side
/// ceiling is the worst case for a human reader. 5 MiB keeps one file to
/// a few hundred records, which both surfaces still render. (It also fits
/// under a git host's per-file size ceiling; that is a side effect of the
/// value, not the reason it was chosen.)
///
/// Records are large and long: a mean of roughly 9,615 bytes, a p99 of
/// roughly 69,650 and a maximum of roughly 135,881, so 5 MiB is about 546
/// records per segment and the live ~10.6 MB archive becomes two segments
/// plus a remainder. The stressor for an editor is therefore bytes per
/// *line* — one record is one JSONL line, so a 546-line file is trivial
/// in line count and heavy in line length — not the line count itself.
///
/// A sealed segment is never appended to, so its diff cost is paid once at
/// seal time; the *current* file is what recurs in diffs. That asymmetry is
/// what makes a bound this size acceptable even though a full segment is
/// one large single addition.
pub const DEFAULT_SEGMENT_MAX_BYTES: u64 = 5_242_880;

/// The floor of the non-zero `archive.segment.max_bytes` form. Below one
/// page a bound produces a file per record or worse; the refusal is
/// cheaper than letting a typo build a hundred thousand files.
pub const MIN_SEGMENT_MAX_BYTES: u64 = 4096;

/// One `archive:` key retired with the eviction and retention capability.
///
/// A retired key is FATAL at config load: an accepted-and-ignored key
/// leaves the operator believing a bound exists. Each route states why the
/// key is gone, that the upgrade deleted nothing, and the sanctioned
/// repair. ONE table: the config error and the `doctor fix` repair both
/// iterate this, never a duplicated literal list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetiredArchiveKey {
    /// The retired key as written in `nask.yaml`, relative to `archive:`.
    pub key: &'static str,
    /// Why it was retired and what replaced it.
    pub why: &'static str,
}

/// The `archive:` keys retired with the eviction and retention capability.
///
/// `nask vault doctor fix --only archive` removes them from `nask.yaml`;
/// [`ArchiveConfig::load_from_config`] refuses them until it does.
pub const RETIRED_ARCHIVE_KEYS: &[RetiredArchiveKey] = &[
    RetiredArchiveKey {
        key: "protected_statuses",
        why: "it existed only to shield statuses from the markdown-count cap, and eviction is \
              withdrawn",
    },
    RetiredArchiveKey {
        key: "hard_limit",
        why: "the markdown-count cap evicted issues from the working tree, and eviction is \
              withdrawn",
    },
    RetiredArchiveKey {
        key: "retention",
        why: "retention is deferred, and no configuration can delete an archived record",
    },
];

/// The message a retired key fails with: the key, that it is retired, why,
/// what bounds the archive now, the sanctioned repair, and the reassurance
/// that the upgrade removed nothing.
///
/// The replacement sentence names the live key: byte-size rotation landed,
/// so `archive.segment.max_bytes` is the bound every closed-log file is
/// held to, and `0` is its supported unbounded form.
pub(crate) fn retired_key_message(retired: &RetiredArchiveKey) -> String {
    let path = format!("archive.{}", retired.key);
    let recovery = if retired.key == "retention" {
        " Records already removed by an earlier retention run are recoverable from version \
         control: git log -p -- issues/.archive/closed.jsonl."
    } else {
        ""
    };
    format!(
        "{path} is retired — {why}. Nothing was deleted by this upgrade, and no record is \
         ever evicted for its size or age: the archive's on-disk size is bounded per file by \
         archive.segment.max_bytes (default {default} bytes; set it to 0 to keep one \
         unbounded log).{recovery} Remove the key with nask vault doctor fix --only \
         archive.",
        why = retired.why,
        default = DEFAULT_SEGMENT_MAX_BYTES,
    )
}

/// The retired key a `config` key path names: the exact `archive.<key>` or
/// a nested child (`archive.retention.max_lines`). `None` for a live key or
/// an unrelated path.
#[must_use]
pub(crate) fn retired_archive_key_for(key: &str) -> Option<&'static RetiredArchiveKey> {
    let rest = key.strip_prefix("archive.")?;
    let name = rest.split('.').next()?;
    RETIRED_ARCHIVE_KEYS
        .iter()
        .find(|retired| retired.key == name)
}

/// The retired keys present in a `nask.yaml` document, in table order.
///
/// The `doctor fix` repair and the config error read the same predicate, so
/// the surface that reports a retired key is the surface that removes it.
/// A document that does not parse as a mapping reports nothing here — its
/// own parse error is the loud failure.
#[must_use]
pub fn retired_archive_keys(yaml: &str) -> Vec<&'static RetiredArchiveKey> {
    let Ok(mapping) = serde_yaml::from_str::<Mapping>(yaml) else {
        return Vec::new();
    };
    let Some(archive) = mapping
        .get(Value::String("archive".to_string()))
        .and_then(Value::as_mapping)
    else {
        return Vec::new();
    };
    RETIRED_ARCHIVE_KEYS
        .iter()
        .filter(|retired| archive.contains_key(Value::String(retired.key.to_string())))
        .collect()
}

impl Default for ArchiveConfig {
    /// The default policy, mirroring the built-in behavior:
    /// closed compacts, every status hydrates.
    fn default() -> Self {
        Self {
            format: ArchiveFormat::Jsonl,
            archive_statuses: vec![IssueStatus::Closed],
            hydrate_statuses: ALL_STATUSES.to_vec(),
            compact_dirty_ratio: None,
            segment_max_bytes: DEFAULT_SEGMENT_MAX_BYTES,
        }
    }
}

impl ArchiveConfig {
    /// The policy derived from the ACTIVE status machine: the defaults
    /// a vault without an `archive:`
    /// key runs, and the block `nask init --write-full` writes.
    ///
    /// - `archive_statuses`: `[closed]` — the terminal compaction set is
    ///   machine-independent.
    /// - `hydrate_statuses`: the machine's reachable set
    ///   ([`StatusMachine::reachable_statuses`]: `sequence ∪ custom ∪
    ///   {blocked, deferred, closed}`) — an archived record must be able
    ///   to materialize for any status the machine can hold.
    /// - Auto dirty-ratio compaction off.
    /// - Rotation on with the [`DEFAULT_SEGMENT_MAX_BYTES`] bound.
    #[must_use]
    pub fn for_machine(machine: &StatusMachine) -> Self {
        Self {
            format: ArchiveFormat::Jsonl,
            archive_statuses: vec![IssueStatus::Closed],
            hydrate_statuses: machine.reachable_statuses(),
            compact_dirty_ratio: None,
            segment_max_bytes: DEFAULT_SEGMENT_MAX_BYTES,
        }
    }

    /// Parse the `archive:` key of a nask.yaml document. A missing key
    /// yields the machine-derived defaults ([`Self::for_machine`]). A
    /// config whose status machine does not resolve (malformed
    /// `status_*` keys) falls back to the static compiled block — the
    /// machine's own parse error surfaces on the status surface, and
    /// archive load must not newly fail. Unknown keys and malformed
    /// values error loudly (the config strictness convention); explicit
    /// keys win over the derived defaults byte-for-byte.
    ///
    /// A retired key ([`RETIRED_ARCHIVE_KEYS`]) is an error, never an
    /// accepted-and-ignored setting: the archive deletes nothing, so a
    /// configured bound that no longer exists would be a lie.
    ///
    /// # Errors
    ///
    /// [`ArchiveError::Config`] when the `archive:` value is not a
    /// mapping, carries a retired or unknown key, an unknown status, or a
    /// value is malformed.
    pub fn load_from_config(yaml: &str) -> Result<Self, ArchiveError> {
        if let Some(retired) = retired_archive_keys(yaml).first() {
            return Err(ArchiveError::Config(retired_key_message(retired)));
        }
        let mapping: Mapping = serde_yaml::from_str(yaml)
            .map_err(|e| ArchiveError::Config(format!("invalid nask.yaml: {e}")))?;
        // The derivation: the active machine's policy when it resolves,
        // else the static compiled fallback (see the doc above).
        let defaults = match StatusMachine::load_from_config(yaml) {
            Ok(machine) => Self::for_machine(&machine),
            Err(_) => Self::default(),
        };
        let Some(archive_value) = mapping.get(Value::String("archive".to_string())) else {
            return Ok(defaults);
        };
        let archive_map = archive_value
            .as_mapping()
            .ok_or_else(|| ArchiveError::Config("archive must be a mapping".to_string()))?;

        let mut config = defaults;
        for (key_value, value) in archive_map {
            let key = key_value
                .as_str()
                .ok_or_else(|| ArchiveError::Config("archive keys must be strings".to_string()))?;
            match key {
                "format" => {
                    let text = value.as_str().ok_or_else(|| {
                        ArchiveError::Config("archive.format must be a string".to_string())
                    })?;
                    config.format = ArchiveFormat::parse(text)?;
                }
                "archive_statuses" | "hydrate_statuses" => {
                    let list = value.as_sequence().ok_or_else(|| {
                        ArchiveError::Config(format!("archive.{key} must be a list of statuses"))
                    })?;
                    let mut statuses = Vec::with_capacity(list.len());
                    for item in list {
                        let text = item.as_str().ok_or_else(|| {
                            ArchiveError::Config(format!("archive.{key} entries must be strings"))
                        })?;
                        statuses.push(IssueStatus::from_str(text).map_err(|_| {
                            ArchiveError::Config(format!(
                                "unknown status {text:?} in archive.{key}"
                            ))
                        })?);
                    }
                    match key {
                        "archive_statuses" => config.archive_statuses = statuses,
                        _ => config.hydrate_statuses = statuses,
                    }
                }
                "compact_dirty_ratio" => {
                    let ratio = value.as_f64().ok_or_else(|| {
                        ArchiveError::Config(
                            "archive.compact_dirty_ratio must be a number in (0, 1]".to_string(),
                        )
                    })?;
                    if !(ratio > 0.0 && ratio <= 1.0) {
                        return Err(ArchiveError::Config(format!(
                            "archive.compact_dirty_ratio must be in (0, 1], got {ratio}"
                        )));
                    }
                    config.compact_dirty_ratio = Some(ratio);
                }
                "segment" => {
                    config.segment_max_bytes = parse_segment_max_bytes(value)?;
                }
                other => {
                    return Err(ArchiveError::Config(format!(
                        "unknown key {other:?} in archive (expected format, archive_statuses, \
                         hydrate_statuses, compact_dirty_ratio, segment)"
                    )));
                }
            }
        }
        Ok(config)
    }
}

/// Parse the `archive.segment:` block: exactly one key, `max_bytes`, whose
/// value is `0` (rotation disabled) or at least [`MIN_SEGMENT_MAX_BYTES`].
/// Unknown children and every non-integer form fail loudly — a bound the
/// tree does not honour is worse than no bound.
fn parse_segment_max_bytes(value: &Value) -> Result<u64, ArchiveError> {
    let segment = value
        .as_mapping()
        .ok_or_else(|| ArchiveError::Config("archive.segment must be a mapping".to_string()))?;
    let mut bound = DEFAULT_SEGMENT_MAX_BYTES;
    for (key_value, bound_value) in segment {
        let key = key_value.as_str().ok_or_else(|| {
            ArchiveError::Config("archive.segment keys must be strings".to_string())
        })?;
        match key {
            "max_bytes" => {
                let bytes = bound_value.as_u64().ok_or_else(|| {
                    ArchiveError::Config(
                        "archive.segment.max_bytes must be a non-negative integer number of bytes \
                         (0 disables rotation)"
                            .to_string(),
                    )
                })?;
                if bytes != 0 && bytes < MIN_SEGMENT_MAX_BYTES {
                    return Err(ArchiveError::Config(format!(
                        "archive.segment.max_bytes must be 0 (rotation disabled) or at least \
                         {MIN_SEGMENT_MAX_BYTES} bytes, got {bytes}: a bound below one page \
                         produces a file per record or worse; raise it, or set it to 0 to keep \
                         one unbounded log"
                    )));
                }
                bound = bytes;
            }
            other => {
                return Err(ArchiveError::Config(format!(
                    "unknown key {other:?} in archive.segment (expected max_bytes)"
                )));
            }
        }
    }
    Ok(bound)
}

/// The default doctor-hygiene dirty-ratio threshold: `0.5`, the Kafka
/// `min.cleanable.dirty.ratio` default — the design's
/// named analogue. Compaction is ON by default (manual + doctor-hygiene
/// triggers; only the AUTO dirty-ratio trigger is config-gated OFF), so
/// an unconfigured `archive.compact_dirty_ratio`
/// uses this default on the manual `doctor --fix` surface.
pub const DEFAULT_DOCTOR_COMPACT_DIRTY_RATIO: f64 = 0.5;

/// The effective doctor-hygiene dirty-ratio threshold for one closed log
/// `archive.compact_dirty_ratio` when configured
/// (the only config key the doctor trigger reads), else
/// [`DEFAULT_DOCTOR_COMPACT_DIRTY_RATIO`], coherent with the auto
/// posture — this threshold gates the MANUAL `doctor --fix` surface only;
/// there is no scheduler or auto-trigger call site in this landing.
#[must_use]
pub fn doctor_compact_threshold(config: &ArchiveConfig) -> f64 {
    config
        .compact_dirty_ratio
        .unwrap_or(DEFAULT_DOCTOR_COMPACT_DIRTY_RATIO)
}

/// Errors from archive reads, appends, and validation.
#[derive(Debug, Error)]
#[allow(clippy::module_name_repetitions)]
pub enum ArchiveError {
    /// An I/O error occurred.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The archive config (`archive:` in nask.yaml) is malformed.
    #[error("config error: {0}")]
    Config(String),
    /// The operator verb was called in a way its contract does not
    /// accept (an empty hydrate id list, conflicting flags).
    #[error("usage error: {0}")]
    Usage(String),
    /// A JSON line could not be (de)serialized.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// An archive line is not a valid issue record.
    #[error("invalid archive record {path}:{line}: {message}")]
    InvalidRecord {
        /// Archive file path (vault-relative on vault-aware surfaces; for
        /// error messages).
        path: String,
        /// 1-based line number.
        line: usize,
        /// Why the record is invalid.
        message: String,
    },
    /// An issue-store operation failed (delegated).
    #[error("issue store error: {0}")]
    Issue(#[from] IssueError),
    /// A subtask operation failed (delegated from the direct-JSON
    /// subtask mutation).
    #[error("subtask error: {0}")]
    Subtask(#[from] crate::subtask::SubtaskError),
    /// A caller-supplied value that must stay on a single line carries a
    /// line break (the direct-JSON history append).
    #[error(transparent)]
    LineBreak(#[from] crate::line_safety::LineBreakViolation),
    /// The issue id is not present in any archive log (direct-JSON
    /// mutations target archived records only).
    #[error("issue not found in the archive: {0}")]
    NotFound(String),
    /// The operator archive verb was asked to compact an issue whose
    /// status is not `closed`: the verb is closed-only and
    /// refuses loudly — live issues are trashed or deleted, never
    /// archived.
    #[error(
        "refusing to archive {id}: status is {status}; only closed issues are \
         archived (use delete for live issues)"
    )]
    NotClosed {
        /// The issue id.
        id: String,
        /// Its current status.
        status: String,
    },
    /// The post-compaction verification failed: the id was compacted but
    /// no archive record resolves for it. This should be unreachable
    /// (the append precedes the file removal under the locks) — a loud
    /// error rather than a silent count mismatch.
    #[error("archive verification failed: no closed record for {0} after compaction")]
    Verification(String),
    /// The id's effective record is a TRASH record: archive mutation
    /// seams refuse to touch a deleted record (deletion
    /// is terminal; the sanctioned reversal is restore).
    #[error(
        "issue {0} is trashed: writes refuse a deleted issue — restore it first \
         (restore / the restore tool), then write against the live file"
    )]
    Trashed(String),
    /// The operator hydrate verb refused: a live markdown file already
    /// exists for the id (the restore clobber-guard class). The overwrite
    /// is explicit (`force`), the skip is explicit (`if_missing`).
    #[error(
        "refusing to hydrate {id}: a live file exists at {path} \
         (use force to overwrite, or if_missing to skip)"
    )]
    LiveFileExists {
        /// The issue id.
        id: String,
        /// The live markdown path the collision was observed at,
        /// vault-root-relative.
        path: String,
    },
    /// The operator hydrate verb was denied by the archive policy
    /// (`archive.hydrate_statuses`): the record's status may not
    /// materialize (the explicit `force` override bypasses the gate).
    #[error("hydration denied: {0}")]
    Hydration(String),
    /// The archived record moved past the caller's token between their
    /// read and their append: a concurrent archive mutation
    /// landed in the read-to-append window, so appending the stale record
    /// would silently clobber it.
    #[error("stale archive version for {target}: sent {expected}, current is {actual}")]
    StaleVersion {
        /// The entity the version bound to (the seam's recovery target).
        target: String,
        /// The caller's version token.
        expected: String,
        /// The effective record's version under the lock.
        actual: String,
    },
    /// An index walk failed (delegated).
    #[error("index error: {0}")]
    Index(#[from] crate::index::IndexError),
}

/// Project an `InvalidRecord` error's log path through the vault's
/// target-path spelling; other archive errors pass through unchanged.
fn project_invalid_record(vault: &Vault, error: ArchiveError) -> ArchiveError {
    match error {
        ArchiveError::InvalidRecord {
            path,
            line,
            message,
        } => {
            let projected = crate::graph::vault_relative_path(vault, Path::new(&path));
            let message = if projected == path {
                message
            } else {
                message.replace(&path, &projected)
            };
            ArchiveError::InvalidRecord {
                path: projected,
                line,
                message,
            }
        }
        other => other,
    }
}

/// What a doctor/lint archive finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub enum ArchiveFindingKind {
    /// The line does not parse as an issue record or a delta record (no
    /// safe repair).
    InvalidRecord,
    /// The line carries a `kind` value that is neither `snapshot` nor
    /// `delta`.
    BadKind,
    /// A delta line appears before any snapshot for its id (the fold
    /// cannot apply it — reads skip it, doctor flags it loudly).
    OrphanDelta,
    /// A file whose name matches `closed*.jsonl` but is neither the
    /// current log nor a well-formed `closed-<YYYY>-<MM>-<NNN>.jsonl`
    /// segment. Never read (its fold position is undefined); reported so
    /// a typo fails loudly. `ArchiveFinding::line` is `0` — a file-level
    /// finding, not a line finding.
    UnexpectedArchiveFile,
    /// A bound breach. Two shapes, one kind, and only one of them is
    /// repairable: a **file** over the bound holding more than one record
    /// (a lowered bound, an atomic multi-record append, or a seal degraded
    /// at the month's ordinal ceiling — a file-level finding, `line` is
    /// `0`) is repaired by the seal, while a **record** larger than
    /// `archive.segment.max_bytes` is indivisible — a JSONL line cannot be
    /// split, so it is kept whole, never truncated, and only its own bound
    /// can clear it (`line` and `id` name it).
    SegmentOverflow,
}

impl ArchiveFindingKind {
    /// Whether a repair can clear a finding of this kind.
    ///
    /// Only [`Self::SegmentOverflow`] has a repair, and only its file-level
    /// shape (see [`ArchiveFinding::is_repairable_bound_breach`]): the seal
    /// splits the file into ordered segments. Every other finding is
    /// **report-only** — a corrupt line cannot be laundered, an unexpected
    /// file has no fold position to restore, an orphan chain has no
    /// snapshot anywhere a rewrite could reconstruct, and an indivisible
    /// record cannot be split. A report-only finding still counts as a
    /// maintenance signal in [`ClosedLogState::due`]; the repair simply
    /// cannot clear it, so the area stays unfixable after the run.
    #[must_use]
    pub const fn repairable(self) -> bool {
        matches!(self, Self::SegmentOverflow)
    }
}

/// One doctor/lint finding about the JSONL archive.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct ArchiveFinding {
    /// The archive file the finding is in.
    pub path: PathBuf,
    /// 1-based line number.
    pub line: usize,
    /// What kind of problem it is.
    pub kind: ArchiveFindingKind,
    /// The record id, when the line parsed far enough to know one.
    pub id: Option<String>,
    /// Human-readable detail.
    pub detail: String,
}

impl ArchiveFinding {
    /// Whether this finding is the one shape a repair clears: a FILE over
    /// the bound holding more than one record, which the seal splits into
    /// ordered segments. Everything else is report-only.
    #[must_use]
    pub const fn is_repairable_bound_breach(&self) -> bool {
        self.kind.repairable() && self.line == 0
    }
}

/// The record-kind discriminator carried by every v3 archive line.
/// v2 snapshot lines — no `kind` key at all — default to
/// [`RecordKind::Snapshot`], so old logs are v3-valid by construction
/// (zero migration).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    /// A full issue snapshot — the current shape plus `"kind":"snapshot"` as
    /// its first key. The default for absent `kind` (v2 lines).
    #[default]
    Snapshot,
    /// A small post-close mutation delta folded onto the last snapshot of
    /// the same id in line order.
    Delta,
}

/// One post-close mutation delta. Each variant's payload
/// replays the exact underlying `Issue` mutation, so a fold reproduces the
/// byte-identical effective record the corresponding direct-JSON mutator
/// produced (comment id assignment, history entry, `updated_at` all come
/// from the same code paths).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DeltaAction {
    /// `Issue::add_comment` — threads the comment, appends
    /// `comment added: <id>` to history, bumps `updated_at`.
    CommentAdd {
        /// Comment body.
        body: String,
        /// Comment author.
        author: String,
        /// Optional reply target (the comment id, `c<N>`).
        reply_to: Option<String>,
    },
    /// `Issue::update_comment` — replaces an existing comment's body
    /// (id, author, and creation time preserved), appends
    /// `comment updated: <id>` to history, bumps `updated_at`.
    CommentUpdate {
        /// The comment id to update (`c<N>`, or a reply `c<N>-r<N>`).
        comment_id: String,
        /// The replacement comment body.
        body: String,
    },
    /// The archived subtask toggle: flips the body marker, refreshes the
    /// structured `subtasks` state, appends the `subtask <n> done|undone`
    /// history entry, bumps `updated_at`.
    SubtaskSet {
        /// 1-based subtask index in the body's `## Subtasks` section.
        index: usize,
        /// Whether the item becomes done (`true`) or undone (`false`).
        done: bool,
        /// Optional recorded reason.
        reason: Option<String>,
        /// Optional recorded actor.
        actor: Option<String>,
    },
    /// A plain history entry (`<at> <action>`) plus `updated_at`.
    HistoryAppend {
        /// The entry text appended after the record's `at` prefix.
        text: String,
    },
    /// Label membership edit: each add mirrors [`Issue::add_label`] (append
    /// an absent label, record `label: +<label>`), each remove mirrors
    /// [`Issue::remove_label`] (drop a present label, record
    /// `label: -<label>`). A duplicate add or missing remove is a fold-time
    /// no-op.
    Labels {
        /// Labels to add, in order.
        add: Vec<String>,
        /// Labels to remove, in order.
        remove: Vec<String>,
    },
    /// [`Issue::set_priority`] — sets the priority and records
    /// `priority: <old> -> <new>`.
    Priority {
        /// The target priority.
        priority: Priority,
    },
    /// Membership edit of the frontmatter `related_issues` list: appends
    /// the id when absent (idempotent). Records no history entry; the
    /// `## Related` body section is body content and stays on the snapshot
    /// path.
    RelatedAdd {
        /// The related issue id.
        target: String,
    },
    /// Removes an id from the frontmatter `related_issues` list; a missing
    /// id is a fold-time no-op.
    RelatedRemove {
        /// The related issue id.
        target: String,
    },
    /// Supersedes edge add: pushes the id onto `supersedes` and records
    /// `supersedes: <id>` (the links seam's mutation). Re-adding an
    /// existing edge is a fold-time no-op.
    SupersedesAdd {
        /// The superseded issue id.
        target: String,
    },
    /// Supersedes edge remove: drops the id from `supersedes` and records
    /// `supersedes: -<id>`. Removing an absent edge is a fold-time no-op.
    SupersedesRemove {
        /// The superseded issue id.
        target: String,
    },
    /// [`Issue::set_status`] — sets the status and records
    /// `status: <old> -> <new>`. A same-status set is a no-op; leaving
    /// `closed` is refused by the mutator and is a fold-time no-op here.
    StatusEvent {
        /// The target status.
        status: IssueStatus,
    },
}

impl DeltaAction {
    /// Replay this delta onto `issue` (in place) with the record's `at`.
    /// Each arm reproduces the exact mutation the corresponding
    /// `Issue` mutator performs, so a fold is byte-identical to the
    /// original sequential mutations (returns the effective record shape
    /// the pre-delta read paths returned). The field arms are infallible:
    /// a fold reader discards errors, so an arm can only no-op on a state
    /// the write path would have refused (a missing label or edge, a
    /// status transition `set_status` refuses).
    ///
    /// # Errors
    ///
    /// [`ArchiveError::Subtask`] for out-of-range subtask indices;
    /// [`ArchiveError::Issue`] for comment errors (malformed bodies,
    /// nested replies).
    fn apply(&self, at: &str, issue: &mut Issue) -> Result<(), ArchiveError> {
        match self {
            Self::CommentAdd {
                body,
                author,
                reply_to,
            } => {
                issue
                    .add_comment(body, author, at, reply_to.as_deref())
                    .map_err(|error| ArchiveError::Issue(IssueError::Parse(error.to_string())))?;
            }
            Self::CommentUpdate { comment_id, body } => {
                issue
                    .update_comment(comment_id, body, at)
                    .map_err(|error| ArchiveError::Issue(IssueError::Parse(error.to_string())))?;
            }
            Self::SubtaskSet {
                index,
                done,
                reason,
                actor,
            } => {
                let (new_body, _item) =
                    crate::subtask::set_subtask_in_body(&issue.body, *index, *done)?;
                if new_body != issue.body {
                    issue.body = new_body;
                    issue.subtasks = crate::subtask::subtasks(&issue.body)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|item| crate::issue::SubtaskEntry {
                            text: item.text,
                            done: item.done,
                        })
                        .collect();
                    issue.updated_at = at.to_string();
                    issue.history.push(format!(
                        "{at} {}",
                        crate::subtask::history_entry(
                            *index,
                            *done,
                            reason.as_deref(),
                            actor.as_deref()
                        )
                    ));
                }
            }
            Self::HistoryAppend { text } => {
                issue.updated_at = at.to_string();
                issue.history.push(format!("{at} {text}"));
            }
            Self::Labels { .. }
            | Self::Priority { .. }
            | Self::RelatedAdd { .. }
            | Self::RelatedRemove { .. }
            | Self::SupersedesAdd { .. }
            | Self::SupersedesRemove { .. }
            | Self::StatusEvent { .. } => self.apply_field(at, issue),
        }
        Ok(())
    }

    /// Replay the field-level arms onto `issue` (in place). None of these
    /// can fail: a fold reader discards errors, so a state the write path
    /// would have refused (a missing label or edge, a status transition
    /// `set_status` refuses) is a no-op here.
    fn apply_field(&self, at: &str, issue: &mut Issue) {
        match self {
            Self::Labels { add, remove } => {
                let mut additions: Vec<&str> = Vec::new();
                {
                    let existing: HashSet<&str> = issue.labels.iter().map(String::as_str).collect();
                    let mut seen: HashSet<&str> = HashSet::new();
                    for label in add {
                        let name = label.as_str();
                        if !existing.contains(name) && seen.insert(name) {
                            additions.push(name);
                        }
                    }
                }
                for label in additions {
                    issue.labels.push(label.to_string());
                    issue.record_change(at, &format!("label: +{label}"));
                }
                if !remove.is_empty() && !issue.labels.is_empty() {
                    for label in remove_labels(&mut issue.labels, remove) {
                        issue.record_change(at, &format!("label: -{label}"));
                    }
                }
            }
            Self::Priority { priority } => {
                let old = issue.priority;
                issue.priority = *priority;
                issue.record_change(at, &format!("priority: {old} -> {priority}"));
            }
            Self::RelatedAdd { target } => {
                if !issue
                    .related_issues
                    .iter()
                    .any(|existing| existing == target)
                {
                    issue.related_issues.push(target.clone());
                }
                issue.updated_at = at.to_string();
            }
            Self::RelatedRemove { target } => {
                if let Some(position) = issue
                    .related_issues
                    .iter()
                    .position(|existing| existing == target)
                {
                    issue.related_issues.remove(position);
                }
                issue.updated_at = at.to_string();
            }
            Self::SupersedesAdd { target } => {
                if crate::links::push_unique(&mut issue.supersedes, target) {
                    issue.record_change(at, &format!("supersedes: {target}"));
                }
            }
            Self::SupersedesRemove { target } => {
                if crate::links::remove_id(&mut issue.supersedes, target) {
                    issue.record_change(at, &format!("supersedes: -{target}"));
                }
            }
            Self::StatusEvent { status } => {
                // `Issue::set_status` refuses leaving `closed` and treats a
                // same-status set as a no-op; the arm mirrors both without
                // the error return a fold reader would discard.
                if (issue.status != IssueStatus::Closed || *status == IssueStatus::Closed)
                    && *status != issue.status
                {
                    let old = issue.status;
                    issue.status = *status;
                    issue.record_change(at, &format!("status: {old} -> {status}"));
                }
            }
            Self::CommentAdd { .. }
            | Self::CommentUpdate { .. }
            | Self::SubtaskSet { .. }
            | Self::HistoryAppend { .. } => {}
        }
    }
}

/// Remove one occurrence per named label from `labels`, preserving the
/// surviving order, and return the labels actually removed in the order
/// `remove` names them (the order [`Issue::remove_label`] records).
fn remove_labels<'a>(labels: &mut Vec<String>, remove: &'a [String]) -> Vec<&'a str> {
    let (dropped, removed) = {
        let mut positions: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, label) in labels.iter().enumerate().rev() {
            positions.entry(label.as_str()).or_default().push(index);
        }
        let mut dropped = vec![false; labels.len()];
        let mut removed: Vec<&str> = Vec::new();
        for label in remove {
            if let Some(slots) = positions.get_mut(label.as_str())
                && let Some(position) = slots.pop()
            {
                dropped[position] = true;
                removed.push(label.as_str());
            }
        }
        (dropped, removed)
    };
    if !removed.is_empty() {
        *labels = std::mem::take(labels)
            .into_iter()
            .zip(dropped)
            .filter_map(|(label, dropped)| (!dropped).then_some(label))
            .collect();
    }
    removed
}

/// One delta line in the append log: the `kind` discriminator, the
/// stable join `id`, the RFC3339 `at` (top-level — it drives every
/// action's `updated_at` effect), the flattened `action` tag + payload,
/// and the write-side canonical-line `content_hash` (the hash-without-hash
/// convention carried to deltas).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeltaRecord {
    /// Always `Delta` on write.
    pub kind: RecordKind,
    /// The issue id this delta folds onto.
    pub id: String,
    /// RFC3339 timestamp of the mutation.
    pub at: String,
    /// The action (internally tagged `"action": <name>` + payload).
    #[serde(flatten)]
    pub action: DeltaAction,
    /// Write-side canonical-line hash (`sha256:<hex>` of the line without
    /// the marker). Absent on hand-written lines; never verified on read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
}

/// The parse result of one archive line: a snapshot carries the full
/// issue; a delta carries the small mutation to fold. The snapshot bytes
/// are boxed so the transient per-line enum stays small (the large-variant
/// lint, and the fold only ever derefs one snapshot at a time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedRecord {
    /// A full issue snapshot.
    Snapshot(Box<Issue>),
    /// A post-close mutation delta.
    Delta(DeltaRecord),
}

/// The append log for status-compacted issues. A vault written by an
/// older nask may also hold records its removed markdown-count cap
/// evicted; every read path folds them identically.
#[must_use]
pub fn closed_archive_path(vault: &Vault) -> PathBuf {
    vault.issues_dir().join(".archive").join("closed.jsonl")
}

/// The append log for deleted (trashed) issues.
#[must_use]
pub fn trash_archive_path(vault: &Vault) -> PathBuf {
    vault.issues_dir().join(".archive").join("trash.jsonl")
}

/// Per-project closed archive path.
/// When `project` is `Some`, the path is
/// `issues/<project>/.archive/closed.jsonl`; otherwise the global path.
#[must_use]
pub fn closed_archive_path_for(vault: &Vault, project: Option<&str>) -> PathBuf {
    match project {
        Some(p) if !p.is_empty() => vault
            .issues_dir()
            .join(p)
            .join(".archive")
            .join("closed.jsonl"),
        _ => closed_archive_path(vault),
    }
}

/// Per-project trash archive path.
#[must_use]
pub fn trash_archive_path_for(vault: &Vault, project: Option<&str>) -> PathBuf {
    match project {
        Some(p) if !p.is_empty() => vault
            .issues_dir()
            .join(p)
            .join(".archive")
            .join("trash.jsonl"),
        _ => trash_archive_path(vault),
    }
}

/// Collect every archive path under the issues tree — the global ones plus
/// per-project ones. Used by the index fingerprint so
/// changes to any archive trigger reindexing.
#[must_use]
pub fn all_archive_paths(vault: &Vault) -> Vec<PathBuf> {
    let mut paths = all_closed_archive_paths(vault);
    paths.extend(all_trash_archive_paths(vault));
    paths
}

/// The current (append-target) closed log's file name.
const CLOSED_LOG_NAME: &str = "closed.jsonl";
/// The sealed-segment name's prefix and suffix:
/// `closed-<YYYY>-<MM>-<NNN>.jsonl`.
const SEGMENT_PREFIX: &str = "closed-";
const JSONL_SUFFIX: &str = ".jsonl";

/// One logical closed-archive log: its canonical (current) append target
/// plus the sealed segments that precede it in the fold order.
///
/// **Total order — the one ordering rule.** Segments sort by
/// `(YYYY-MM, NNN)` ascending, then the current file; within a file, line
/// order. Timestamps are never an ordering input (they are
/// `list --since/--until` inputs only).
///
/// The `-` separator is load-bearing: `-` (0x2D) sorts before `.`
/// (0x2E), so a plain `closed*.jsonl` glob is already in fold order. An
/// `_` separator (0x5F) would sort after `.` and silently invert the
/// fold for every shell user.
///
/// Every fold consumer takes the ordered sequence from here — there is no
/// second ordering rule in the crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedLog {
    /// The canonical append target, `closed.jsonl`. Every mutation
    /// appends here, and the per-log flock is keyed on this path.
    current: PathBuf,
    /// Sealed segments, ascending by `(YYYY-MM, NNN)`.
    segments: Vec<PathBuf>,
}

impl ClosedLog {
    /// The canonical append target (`closed.jsonl`) — the only file a
    /// mutation may append to, and the lock key for the whole log.
    #[must_use]
    pub fn current(&self) -> &Path {
        &self.current
    }

    /// The sealed segments, ascending by `(YYYY-MM, NNN)`.
    #[must_use]
    pub fn segments(&self) -> &[PathBuf] {
        &self.segments
    }

    /// Every file of the log in total order: segments ascending, then the
    /// current file. The current path is included even when it does not
    /// exist yet (a segment-only log still reads).
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut paths = self.segments.clone();
        paths.push(self.current.clone());
        paths
    }

    /// Whether `path` is one of this log's files — the current file or a
    /// segment.
    #[must_use]
    pub fn contains(&self, path: &Path) -> bool {
        self.current == path || self.segments.iter().any(|segment| segment == path)
    }
}

/// Whether `name` is a well-formed sealed segment name:
/// `closed-` + `YYYY` + `-` + `MM` + `-` + `NNN` + `.jsonl`
/// (for example `closed-2026-11-001.jsonl`).
fn is_segment_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_prefix(SEGMENT_PREFIX)
        .and_then(|rest| rest.strip_suffix(JSONL_SUFFIX))
    else {
        return false;
    };
    let bytes = stem.as_bytes();
    // `YYYY-MM-NNN`: 4 digits, `-`, 2 digits, `-`, 3 digits — 11 bytes.
    bytes.len() == 11
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..].iter().all(u8::is_ascii_digit)
}

/// Whether `name` looks like a closed-log file at all
/// (`closed*.jsonl`). A name matching this but neither the current name
/// nor a well-formed segment is reported, never read.
fn is_closed_log_name(name: &str) -> bool {
    name.starts_with("closed") && name.ends_with(JSONL_SUFFIX)
}

/// The directories that may hold a closed log: the global `.archive/`
/// first, then per-project `.archive/` directories sorted by path.
fn closed_log_dirs(vault: &Vault) -> Vec<PathBuf> {
    let mut dirs = vec![vault.issues_dir().join(".archive")];
    if let Ok(entries) = fs::read_dir(vault.issues_dir()) {
        let mut project: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.file_name().is_some_and(|name| name != ".archive") {
                project.push(path.join(".archive"));
            }
        }
        project.sort();
        dirs.extend(project);
    }
    dirs
}

/// The closed log rooted in `dir` — its `closed.jsonl` plus every sealed
/// segment — and the names in `dir` that match `closed*.jsonl` without
/// being either form. `None` when no log file exists in `dir`.
fn closed_log_in(dir: &Path) -> (Option<ClosedLog>, Vec<PathBuf>) {
    let current = dir.join(CLOSED_LOG_NAME);
    let mut segments = Vec::new();
    let mut unexpected = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name == CLOSED_LOG_NAME || !is_closed_log_name(name) {
                continue;
            }
            if !is_segment_name(name) {
                unexpected.push(path);
            } else if path.is_file() {
                segments.push(path);
            }
        }
    }
    // Fixed-width, zero-padded names: lexicographic order of the file
    // name IS `(YYYY-MM, NNN)` order.
    segments.sort();
    unexpected.sort();
    let exists = current.is_file() || !segments.is_empty();
    let log = exists.then_some(ClosedLog { current, segments });
    (log, unexpected)
}

/// The logical closed log that `path` belongs to (its current file or one
/// of its segments), or `None` for any other path (a trash log, a foreign
/// file).
fn closed_log_containing(path: &Path) -> Option<ClosedLog> {
    let dir = path.parent()?;
    let (log, _) = closed_log_in(dir);
    log.filter(|log| log.contains(path))
}

/// Collect every closed log under the issues tree — the global one first,
/// then per-project ones sorted by path. Public so the CLI doctor can
/// iterate the doctor-hygiene compaction candidates; the trash logs are
/// deliberately excluded (trash stays ephemeral and full-snapshot;
/// compaction targets the closed logs only).
#[must_use]
pub fn all_closed_logs(vault: &Vault) -> Vec<ClosedLog> {
    closed_log_dirs(vault)
        .into_iter()
        .filter_map(|dir| closed_log_in(&dir).0)
        .collect()
}

/// Every file of every closed log in total order (the flattened view:
/// each log's segments ascending, then its current file).
#[must_use]
pub fn all_closed_archive_paths(vault: &Vault) -> Vec<PathBuf> {
    all_closed_logs(vault)
        .into_iter()
        .flat_map(|log| log.paths())
        .collect()
}

/// Every file under the issues tree whose name matches `closed*.jsonl`
/// but is neither the current log nor a well-formed segment. Such a file
/// is never read — its position in the fold would be undefined — and is
/// reported instead, so a typo fails loudly.
#[must_use]
pub fn unexpected_closed_archive_files(vault: &Vault) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for dir in closed_log_dirs(vault) {
        paths.extend(closed_log_in(&dir).1);
    }
    paths
}

/// Collect every `trash.jsonl` path under the issues tree.
fn all_trash_archive_paths(vault: &Vault) -> Vec<PathBuf> {
    archive_paths_under(vault, "trash.jsonl")
}

/// Walk `issues/` and collect every `filename` found in `.archive/`
/// subdirectories (global + per-project).
fn archive_paths_under(vault: &Vault, filename: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let global = vault.issues_dir().join(".archive").join(filename);
    if global.is_file() {
        paths.push(global);
    }
    // Per-project: any subdirectory that has .archive/filename
    if let Ok(entries) = fs::read_dir(vault.issues_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.file_name().is_some_and(|n| n != ".archive") {
                let archive = path.join(".archive").join(filename);
                if archive.is_file() {
                    paths.push(archive);
                }
            }
        }
    }
    paths
}

/// `sha256:<hex>` of `text`. The archive's canonical-line hash: computed
/// over the canonical JSON line (the issue record without its own
/// `content_hash` key) on every append — write-side-only, no read path
/// verifies it.
#[must_use]
pub fn content_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    format!("sha256:{hex}")
}

/// The canonical JSON of an issue: every field serialized in struct
/// order. The [`crate::issue::Issue`] struct does not carry a
/// `content_hash` field, so the plain serialization IS the canonical
/// line (without the record discriminator — see
/// [`canonical_snapshot_line`]).
#[must_use]
pub fn canonical_line(issue: &Issue) -> String {
    // Serialization of an Issue cannot fail (string/int/bool fields only);
    // the fallback is unreachable.
    serde_json::to_string(issue).unwrap_or_default()
}

/// The canonical **snapshot** line for `issue` — the v3 record WITHOUT
/// the `content_hash` marker: `"kind":"snapshot"` leading the issue
/// canonical. [`archive_line`] hashes this and appends it as the marker
/// (hash-without-hash), so a stored snapshot line always verifies against
/// its own canonical form.
#[must_use]
pub fn canonical_snapshot_line(issue: &Issue) -> String {
    let canonical = canonical_line(issue);
    // Drop the outer braces so `kind` becomes the first key.
    let inner = &canonical[1..canonical.len() - 1];
    format!(r#"{{"kind":"snapshot",{inner}}}"#)
}

/// The full archive **snapshot** line for an issue: the
/// `"kind":"snapshot"` discriminator leading the canonical JSON, plus
/// a `content_hash` key computed over the canonical line and appended as
/// the last key (struct order is preserved — the marker is the only
/// non-struct key; the hash now covers the kind-inclusive canonical line,
/// hash-without-hash). The structured subtask state (`subtasks`, archive
/// v2) is populated from the body's `## Subtasks` section when the
/// record does not carry it yet — a direct mutation gets it derived
/// here, so every archived record carries the checklist state.
///
/// # Errors
///
/// [`ArchiveError::Json`] when serialization fails (unreachable for
/// `Issue`).
pub fn archive_line(issue: &Issue) -> Result<String, ArchiveError> {
    let mut line = issue.clone();
    if line.subtasks.is_empty() {
        line.subtasks = crate::subtask::subtasks(&line.body)
            .unwrap_or_default()
            .into_iter()
            .map(|item| crate::issue::SubtaskEntry {
                text: item.text,
                done: item.done,
            })
            .collect();
    }
    // The snapshot discriminator leads the canonical line; the marker
    // is the hash-without-hash of that kind-inclusive canonical.
    let with_kind = canonical_snapshot_line(&line);
    let hash = content_hash(&with_kind);
    let mut text = with_kind;
    debug_assert!(text.ends_with('}'), "issue JSON is an object");
    // The marker is appended as the last key: the canonical line is the
    // same JSON without it, so the stored line always verifies against
    // its own canonical form (hash-without-hash).
    text.pop();
    let _ = write!(text, ",\"content_hash\":\"{hash}\"}}");
    Ok(text)
}

/// Whether `path` is a trash log (`trash.jsonl` under any `.archive/`),
/// which must stay FULL-SNAPSHOT-ONLY — the delta
/// machinery skips trash (ephemeral, gitignored).
#[must_use]
pub(crate) fn is_trash_log(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "trash.jsonl")
}

/// The record line a direct-JSON mutation appends for its resolved log
/// (`ArchivedLockedRead.path`, held under the flock): a DELTA on a CLOSED
/// log (the fold replays it), or a corrected full SNAPSHOT on a TRASH
/// log (trash stays full-snapshot-only; the delta machinery skips
/// trash).
pub(crate) fn emitted_line_for(
    path: &Path,
    id: &str,
    at: &str,
    action: &DeltaAction,
    resnapshot: &Issue,
) -> Result<String, ArchiveError> {
    if is_trash_log(path) {
        archive_line(resnapshot)
    } else {
        delta_line(id, at, action)
    }
}

/// The record lines a multi-action mutation appends for its resolved log
/// (`ArchivedLockedRead.path`, held under the flock): one delta line per
/// action on a CLOSED log, or a single corrected full SNAPSHOT on a TRASH
/// log (trash stays full-snapshot-only). The caller appends the returned
/// lines as one atomic batch.
pub(crate) fn emitted_lines_for(
    path: &Path,
    id: &str,
    at: &str,
    actions: &[DeltaAction],
    resnapshot: &Issue,
) -> Result<Vec<String>, ArchiveError> {
    if is_trash_log(path) {
        return Ok(vec![archive_line(resnapshot)?]);
    }
    actions
        .iter()
        .map(|action| delta_line(id, at, action))
        .collect()
}

/// Apply `actions` to `issue` in order; any arm error aborts the replay.
fn replay_actions(
    issue: &mut Issue,
    at: &str,
    actions: &[DeltaAction],
) -> Result<(), ArchiveError> {
    for action in actions {
        action.apply(at, issue)?;
    }
    Ok(())
}

/// The delta actions that turn `before` into `after`, in the fixed order
/// `status_event`, `priority`, `labels`, `related_add`/`related_remove`,
/// `supersedes_add`/`supersedes_remove`, then any appended history entries
/// the `at` timestamp can carry. Returns `None` when any part of the change
/// lies outside the vocabulary — a body edit, a field without an action, a
/// history entry the actions would not write — or when replaying the
/// candidates onto `before` does not reproduce `after` exactly, so the
/// caller re-snapshots instead of emitting a delta that folds to another
/// record.
fn delta_actions_between(before: &Issue, after: &Issue) -> Option<Vec<DeltaAction>> {
    if before == after {
        return Some(Vec::new());
    }
    let at = after.updated_at.as_str();
    let mut actions = Vec::new();
    if before.status != after.status {
        actions.push(DeltaAction::StatusEvent {
            status: after.status,
        });
    }
    if before.priority != after.priority {
        actions.push(DeltaAction::Priority {
            priority: after.priority,
        });
    }
    if before.labels != after.labels {
        let before_set: HashSet<&str> = before.labels.iter().map(String::as_str).collect();
        let after_set: HashSet<&str> = after.labels.iter().map(String::as_str).collect();
        let add = after
            .labels
            .iter()
            .filter(|label| !before_set.contains(label.as_str()))
            .cloned()
            .collect();
        let remove = ordered_label_removals(before, after, &after_set);
        actions.push(DeltaAction::Labels { add, remove });
    }
    if before.related_issues != after.related_issues {
        let before_set: HashSet<&str> = before.related_issues.iter().map(String::as_str).collect();
        let after_set: HashSet<&str> = after.related_issues.iter().map(String::as_str).collect();
        for target in &after.related_issues {
            if !before_set.contains(target.as_str()) {
                actions.push(DeltaAction::RelatedAdd {
                    target: target.clone(),
                });
            }
        }
        for target in &before.related_issues {
            if !after_set.contains(target.as_str()) {
                actions.push(DeltaAction::RelatedRemove {
                    target: target.clone(),
                });
            }
        }
    }
    if before.supersedes != after.supersedes {
        let before_set: HashSet<&str> = before.supersedes.iter().map(String::as_str).collect();
        let after_set: HashSet<&str> = after.supersedes.iter().map(String::as_str).collect();
        for target in &after.supersedes {
            if !before_set.contains(target.as_str()) {
                actions.push(DeltaAction::SupersedesAdd {
                    target: target.clone(),
                });
            }
        }
        for target in &before.supersedes {
            if !after_set.contains(target.as_str()) {
                actions.push(DeltaAction::SupersedesRemove {
                    target: target.clone(),
                });
            }
        }
    }
    let mut replayed = before.clone();
    replay_actions(&mut replayed, at, &actions).ok()?;
    if replayed != *after {
        if !after.history.starts_with(&replayed.history) {
            return None;
        }
        let extras = &after.history[replayed.history.len()..];
        if extras.is_empty() {
            return None;
        }
        let prefix = format!("{at} ");
        for entry in extras {
            let text = entry.strip_prefix(&prefix)?;
            actions.push(DeltaAction::HistoryAppend {
                text: text.to_string(),
            });
        }
        let mut replayed = before.clone();
        replay_actions(&mut replayed, at, &actions).ok()?;
        if replayed != *after {
            return None;
        }
    }
    Some(actions)
}

/// The labels `after` drops from `before`, ordered as the write path
/// removed them: the `label: -<name>` history entries appended at
/// `after.updated_at` name the order, and labels the history does not carry
/// keep the stored list order. A history entry the record does not hold
/// leaves the remaining labels in stored order, so the exact-replay gate
/// still decides whether the derived delta is emitted.
fn ordered_label_removals(before: &Issue, after: &Issue, after_set: &HashSet<&str>) -> Vec<String> {
    let stored: Vec<&str> = before
        .labels
        .iter()
        .filter(|label| !after_set.contains(label.as_str()))
        .map(String::as_str)
        .collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for label in &stored {
        *counts.entry(*label).or_insert(0) += 1;
    }
    let mut ordered: Vec<String> = Vec::with_capacity(stored.len());
    if after.history.starts_with(&before.history) {
        let prefix = format!("{} label: -", after.updated_at);
        for entry in &after.history[before.history.len()..] {
            let Some(label) = entry.strip_prefix(&prefix) else {
                continue;
            };
            if let Some(count) = counts.get_mut(label)
                && *count > 0
            {
                *count -= 1;
                ordered.push(label.to_string());
            }
        }
    }
    for label in stored {
        if let Some(count) = counts.get_mut(label)
            && *count > 0
        {
            *count -= 1;
            ordered.push(label.to_string());
        }
    }
    ordered
}

/// The record lines a record-level write appends to `path` for `after`:
/// one delta line per derived action when the change from `before` lies in
/// the delta vocabulary and folds back to `after` exactly, or a full
/// snapshot otherwise (a first record, a body edit, a field outside the
/// vocabulary). A change that leaves `after` equal to `before` appends
/// nothing. TRASH logs always re-snapshot.
pub(crate) fn emitted_record_lines(
    path: &Path,
    before: Option<&Issue>,
    after: &Issue,
) -> Result<Vec<String>, ArchiveError> {
    if is_trash_log(path) {
        return Ok(vec![archive_line(after)?]);
    }
    if let Some(before) = before
        && let Some(actions) = delta_actions_between(before, after)
    {
        if actions.is_empty() {
            return Ok(Vec::new());
        }
        return emitted_lines_for(path, &after.id, &after.updated_at, &actions, after);
    }
    Ok(vec![archive_line(after)?])
}

/// Serialize a **delta** record for the append log: `kind:"delta"`,
/// the stable join `id`, the RFC3339 `at`, the flattened `action` payload,
/// and a write-side canonical-line `content_hash` over the line without
/// the marker (the hash-without-hash convention carried to deltas).
///
/// # Errors
///
/// [`ArchiveError::Json`] when serialization fails (unreachable for the
/// delta record shape).
pub fn delta_line(id: &str, at: &str, action: &DeltaAction) -> Result<String, ArchiveError> {
    let mut record = DeltaRecord {
        kind: RecordKind::Delta,
        id: id.to_string(),
        at: at.to_string(),
        action: action.clone(),
        content_hash: String::new(),
    };
    // Canonical: the same JSON without the (empty-skipped) marker key.
    let canonical = serde_json::to_string(&record)?;
    record.content_hash = content_hash(&canonical);
    Ok(serde_json::to_string(&record)?)
}

/// Cheap record-kind discriminator: delta lines are serialized with
/// `kind` as their FIRST key, so a prefix match is unambiguous against
/// every other record (v3 snapshots lead with `"kind":"snapshot"`; v2
/// lines lead with an issue field). `None` means a `kind` value that is
/// neither `snapshot` nor `delta` (doctor flags it as
/// [`ArchiveFindingKind::BadKind`]).
fn record_kind_of(text: &str) -> Option<RecordKind> {
    let trimmed = text.trim_start();
    if trimmed.starts_with(r#"{"kind":"delta"#) {
        Some(RecordKind::Delta)
    } else if trimmed.starts_with(r#"{"kind":""#) {
        if trimmed.starts_with(r#"{"kind":"snapshot""#) {
            Some(RecordKind::Snapshot)
        } else {
            None
        }
    } else {
        Some(RecordKind::Snapshot)
    }
}

/// Parse one archive line into a typed record (snapshot Issue or delta),
/// dispatching on the line's `kind` discriminator. v2 lines with no
/// `kind` parse as snapshots (zero migration). A `kind` value that is
/// neither `snapshot` nor `delta` is a loud [`ArchiveError::InvalidRecord`]
/// (doctor classifies it as [`ArchiveFindingKind::BadKind`]).
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when the line is neither a valid issue
/// snapshot nor a valid delta record.
pub fn parse_archive_record(
    path: &str,
    line: usize,
    text: &str,
) -> Result<ParsedRecord, ArchiveError> {
    match record_kind_of(text) {
        Some(RecordKind::Snapshot) => parse_archived_snapshot(path, line, text)
            .map(|issue| ParsedRecord::Snapshot(Box::new(issue))),
        Some(RecordKind::Delta) => serde_json::from_str::<DeltaRecord>(text)
            .map(ParsedRecord::Delta)
            .map_err(|error| ArchiveError::InvalidRecord {
                path: path.to_string(),
                line,
                message: error.to_string(),
            }),
        None => Err(ArchiveError::InvalidRecord {
            path: path.to_string(),
            line,
            message: "the kind field must be \"snapshot\", \"delta\", or absent".to_string(),
        }),
    }
}

/// Parse a snapshot line (`kind: snapshot`, or a legacy v2 line without
/// the key) as an issue record.
fn parse_archived_snapshot(path: &str, line: usize, text: &str) -> Result<Issue, ArchiveError> {
    parse_archive_line(path, line, text).map_err(|error| ArchiveError::InvalidRecord {
        path: path.to_string(),
        line,
        message: error.to_string(),
    })
}

/// Parse one archive line as an issue record. `path` and `line` are used
/// only for error messages. Snapshot-only: delta lines do not deserialize
/// into an issue (use [`parse_archive_record`] for the kind-aware read).
///
/// # Errors
///
/// - [`IssueError::Parse`] when the line is not a valid issue JSON (a
///   retired numeric `priority` is the common case for records written
///   before the named-value migration).
pub fn parse_archive_line(path: &str, line: usize, text: &str) -> Result<Issue, IssueError> {
    serde_json::from_str(text)
        .map_err(|e| IssueError::Parse(format!("{path}:{line}: invalid archive record: {e}")))
}

/// Resolve an issue from the archive by id. Search order is trash then
/// closed (the most recent event wins); within a closed log the last line
/// for the id in total order wins (segments ascending, then the current
/// file). Corrupt lines are skipped — doctor owns corruption reports,
/// reads stay lenient so one bad line cannot brick lookups.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn read_archived(vault: &Vault, id: &str) -> Result<Option<Issue>, IssueError> {
    // Search all trash archives first, then all closed logs
    for path in &all_trash_archive_paths(vault) {
        if let Some(issue) = last_record_for(path, id)? {
            return Ok(Some(issue));
        }
    }
    for log in all_closed_logs(vault) {
        if let Some(issue) = last_record_in_log(&log, id)? {
            return Ok(Some(issue));
        }
    }
    Ok(None)
}

/// Resolve an issue from the closed archive only (used by delete, which
/// treats already-trashed records as terminal).
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn read_closed_archived(vault: &Vault, id: &str) -> Result<Option<Issue>, IssueError> {
    for log in all_closed_logs(vault) {
        if let Some(issue) = last_record_in_log(&log, id)? {
            return Ok(Some(issue));
        }
    }
    Ok(None)
}

/// Resolve an issue from the TRASH archive only (restore
/// target). The closed archive is deliberately not searched: a
/// closed-archived issue was never deleted, so restore must not surface
/// it. Trash logs are full-snapshot-only (the delta machinery
/// skips trash via `is_trash_log`), so the last line for the id IS its
/// effective trashed state.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn read_trashed(vault: &Vault, id: &str) -> Result<Option<Issue>, IssueError> {
    for path in &all_trash_archive_paths(vault) {
        if let Some(issue) = last_record_for(path, id)? {
            return Ok(Some(issue));
        }
    }
    Ok(None)
}

/// Remove every trash record for `id` — the restore mirror of
/// [`compact_to_trash`]. Under the per-archive-path flock
/// each trash log is rewritten through the validated temp+rename path,
/// dropping ALL lines whose id matches (trash is full-snapshot-only, so
/// the last line for the id is its effective state and removing every
/// line for the id prunes exactly the restored record; other ids' lines
/// are preserved verbatim). A log with no matching lines is untouched; a
/// missing log is a no-op.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when a pre-existing line does not
/// parse (a corrupt log rejects the rewrite loudly);
/// [`ArchiveError::Io`] on filesystem errors.
/// Remove every trash record for `id` — the bare prune of
/// [`remove_trash_record_checked`]. Under the
/// per-archive-path flock each trash log is rewritten through the
/// validated temp+rename path, dropping ALL lines whose id matches (trash
/// is full-snapshot-only, so the last line for the id is its effective
/// state and removing every line for the id prunes exactly the restored
/// record; other ids' lines are preserved verbatim). A log with no
/// matching lines is untouched; a missing log is a no-op.
///
/// Prefer the checked variant for restore: this unchecked prune drops
/// every record for the id, so a CONCURRENT re-trash that appended a newer
/// record between the restore's read and this prune would be silently
/// undone — the race [`remove_trash_record_checked`] exists to close.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when a pre-existing line does not
/// parse (a corrupt log rejects the rewrite loudly);
/// [`ArchiveError::Io`] on filesystem errors.
pub fn remove_trash_record(vault: &Vault, id: &str) -> Result<(), ArchiveError> {
    for path in all_trash_archive_paths(vault) {
        remove_trash_record_in(vault, &path, id)?;
    }
    Ok(())
}

/// The flock-guarded per-log core of [`remove_trash_record`].
fn remove_trash_record_in(vault: &Vault, path: &Path, id: &str) -> Result<(), ArchiveError> {
    if !path.is_file() {
        return Ok(());
    }
    let _lock = crate::edit_batch::lock_archive_path(vault, path)?;
    remove_trash_record_unlocked(vault, path, id)
}

/// The flock-free per-log rewrite of [`remove_trash_record_in`]: the
/// caller already holds the per-trash-log flock (or uses it under the
/// single critical section of [`remove_trash_record_checked`]).
fn remove_trash_record_unlocked(vault: &Vault, path: &Path, id: &str) -> Result<(), ArchiveError> {
    let text = fs::read_to_string(path)?;
    let display = crate::graph::vault_relative_path(vault, path);
    let mut kept: Vec<String> = Vec::new();
    let mut changed = false;
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let record = parse_archive_record(&display, idx + 1, line)?;
        let record_id = match &record {
            ParsedRecord::Snapshot(issue) => &issue.id,
            ParsedRecord::Delta(delta) => &delta.id,
        };
        if record_id == id {
            changed = true;
        } else {
            kept.push(line.to_string());
        }
    }
    if !changed {
        return Ok(());
    }
    let mut full = String::new();
    for line in kept {
        full.push_str(&line);
        full.push('\n');
    }
    crate::edit_batch::write_atomic_prefixed(path, &full, "nask-archive").map_err(ArchiveError::Io)
}

/// The COMPLETE-RMW trash prune for restore (mirroring the
/// flock-spanning standard): under the per-trash-log flock the
/// effective record is re-read and compared to the state restore just
/// resurrected. Pruning is refused loudly
/// ([`ArchiveError::StaleVersion`]) when the effective record changed —
/// a concurrent re-trash appended a newer snapshot, which must NOT be
/// silently undone by a stale restore. A record that is already gone is a
/// no-op (a previous restore pruned it; the resurrected file stands).
///
/// # Errors
///
/// [`ArchiveError::StaleVersion`] when the effective record differs from
/// `expected` (a concurrent re-trash — the newer record survives);
/// [`ArchiveError::InvalidRecord`] / [`ArchiveError::Io`] on log errors.
pub fn remove_trash_record_checked(vault: &Vault, expected: &Issue) -> Result<(), ArchiveError> {
    let Some(path) = resolve_trash_path_for_id(vault, &expected.id) else {
        // No trash log carries the id: the record was already pruned by
        // an earlier restore (or never re-appeared) — the resurrected
        // file stands; nothing to do.
        return Ok(());
    };
    let _lock = crate::edit_batch::lock_archive_path(vault, &path)?;
    match last_record_for(&path, &expected.id)? {
        Some(current) if current.version() == expected.version() => {
            // The effective record is still exactly what we restored:
            // prune it (all lines for the id — the effective state is the
            // resurrected one, older superseded lines are stale).
            remove_trash_record_unlocked(vault, &path, &expected.id)
        }
        Some(current) => Err(ArchiveError::StaleVersion {
            target: expected.id.clone(),
            expected: expected.version(),
            actual: current.version(),
        }),
        None => Ok(()),
    }
}

/// The trash log path that carries the last record for `id`,
/// or `None` when no trash log does (the restore-side sibling of
/// [`resolve_closed_path_for_id`], which errors — restore treats
/// already-pruned as a no-op and only a CARRYING path proceeds to the
/// version check).
fn resolve_trash_path_for_id(vault: &Vault, id: &str) -> Option<PathBuf> {
    all_trash_archive_paths(vault)
        .into_iter()
        .find(|path| last_record_for(path, id).is_ok_and(|r| r.is_some()))
}

/// The folded effective record for `id` in ONE archive log path — the
/// per-file sibling of [`effective_record_in_log`], used by the TRASH path
/// of target resolution (`last_archive_record`): trash is never segmented,
/// so the per-file read is its complete fold, and the fold still resolves
/// an id whose most recent lines are deltas. A closed log must go through
/// [`effective_record_in_log`].
pub(crate) fn effective_record_in(path: &Path, id: &str) -> Result<Option<Issue>, IssueError> {
    last_record_for(path, id)
}

// ---------------------------------------------------------------------------
// Direct JSON mutation (archive v2): archived records are
// edited in place as JSON — parse the effective line, mutate the serde
// struct, append the corrected record with a fresh canonical-line hash.
// No markdown round-trip; the append-only convention (last line wins)
// keeps mutations one-line git diffs.
// ---------------------------------------------------------------------------

/// Append a mutated record back to the archive log it came from (trash
/// first, then closed — the same order as [`read_archived`]). A
/// record-level change that lies in the delta vocabulary appends delta
/// line(s); any other change appends a full snapshot with a fresh
/// canonical-line hash computed over its canonical line. Returns the log
/// path the record was written to.
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when no log carries a record for the id;
/// [`ArchiveError::Io`] / [`ArchiveError::Json`] on failures.
pub fn write_archived(vault: &Vault, issue: &Issue) -> Result<PathBuf, ArchiveError> {
    // Resolve the log path, then mutate inside the same per-archive-path
    // critical section as the append: the record lookup and
    // the corrected-record append are one serialized read-modify-rename,
    // so a concurrent writer cannot interleave between them.
    let resolved = resolve_log_for(vault, issue)?;
    let _lock = crate::edit_batch::lock_archive_path(vault, &resolved)?;
    write_archived_locked(vault, issue)
}

/// The locked variant of [`write_archived`] for callers that ALREADY hold
/// the per-archive-path flock (the batch editor's archived Reappended
/// path, whose `lock_target` is the same path-keyed lock): resolve, derive
/// the delta lines for the change against the effective record under the
/// lock, and append them without a nested (deadlocking) acquire. A change
/// outside the delta vocabulary re-snapshots.
pub(crate) fn write_archived_locked(vault: &Vault, issue: &Issue) -> Result<PathBuf, ArchiveError> {
    // Re-resolve inside the lock: the effective log may have changed
    // since a pre-lock resolution by the caller.
    let path = resolve_log_for(vault, issue)?;
    // Never append a mutation into a trash log — deletion is
    // terminal; `restore` (which prunes the record) is the reversal.
    if is_trash_log(&path) {
        return Err(ArchiveError::Trashed(issue.id.clone()));
    }
    let before = read_archived_locked(vault, &path, &issue.id)?;
    let lines = emitted_record_lines(&path, before.as_ref(), issue)?;
    if !lines.is_empty() {
        append_line_impl_silent(vault, &path, &lines, chrono::Utc::now())?;
    }
    Ok(path)
}

/// The log path that carries a record for `issue` (trash first,
/// then closed, per-project then global — the same order as
/// [`read_archived`]). A closed hit maps to that log's CURRENT file:
/// appending a delta into a sealed segment would place today's write
/// before every later segment in the fold — silent corruption — and the
/// current path is the one lock key for the whole logical log.
fn resolve_log_for(vault: &Vault, issue: &Issue) -> Result<PathBuf, ArchiveError> {
    let project = issue.project.as_deref();
    let trash = trash_archive_path_for(vault, project);
    let closed = closed_archive_path_for(vault, project);
    if last_record_for(&trash, &issue.id)?.is_some() {
        return Ok(trash);
    }
    if let Some(path) = closed_log_path_carrying(&closed, &issue.id)? {
        return Ok(path);
    }
    // Fall back: search global archives too (migration from global to per-project)
    let global_trash = trash_archive_path(vault);
    let global_closed = closed_archive_path(vault);
    for path in [&global_trash, &global_closed] {
        if *path != trash && *path != closed && last_record_for(path, &issue.id)?.is_some() {
            return Ok(path.clone());
        }
    }
    if global_closed != closed
        && let Some(path) = closed_log_path_carrying(&global_closed, &issue.id)?
    {
        return Ok(path);
    }
    Err(ArchiveError::NotFound(issue.id.clone()))
}

/// The CURRENT file of the closed log rooted at `current`'s directory when
/// that log carries `id` anywhere in its total order; `None` otherwise.
fn closed_log_path_carrying(current: &Path, id: &str) -> Result<Option<PathBuf>, ArchiveError> {
    let Some(dir) = current.parent() else {
        return Ok(None);
    };
    let (log, _) = closed_log_in(dir);
    match log {
        Some(log)
            if last_record_in_log(&log, id)
                .map_err(ArchiveError::Issue)?
                .is_some() =>
        {
            Ok(Some(log.current))
        }
        _ => Ok(None),
    }
}

/// The log path that carries the last record for `id`, walked
/// in the same order as [`read_archived`] (all trash logs first, then all
/// closed logs) — the path a direct-JSON mutator must hold the
/// per-archive-path flock on so its read-modify-append is one critical
/// section. A closed hit maps to that log's CURRENT file (the one lock key
/// per logical log).
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when no archive log carries a record for
/// `id`; [`IssueError`] from the archive read on I/O failures.
fn resolve_log_path_for_id(vault: &Vault, id: &str) -> Result<PathBuf, ArchiveError> {
    for path in all_trash_archive_paths(vault) {
        if last_record_for(&path, id)?.is_some() {
            return Ok(path);
        }
    }
    for log in all_closed_logs(vault) {
        if last_record_in_log(&log, id)
            .map_err(ArchiveError::Issue)?
            .is_some()
        {
            return Ok(log.current);
        }
    }
    Err(ArchiveError::NotFound(id.to_string()))
}

/// The flock-guarded read for a direct-JSON mutator: the
/// per-archive-path flock plus the last record for `id` read under it, and
/// the path the lock covers. The caller's read → validate → append stays
/// inside ONE of those critical sections, so a concurrent process can
/// never build a corrected record from a stale snapshot (the cross-process
/// TOCTOU is closed — the read is not outside the flock).
pub struct ArchivedLockedRead {
    /// The per-archive-path flock — held while this value is alive, so
    /// the caller's corrected-record append happens under the same lock.
    _lock: std::fs::File,
    /// The locked log path: where `record` was read and where the
    /// corrected record must be re-appended under the same critical
    /// section.
    pub path: PathBuf,
    /// The last record for the requested id under the lock, when present.
    pub record: Option<Issue>,
}

/// Resolve the log that carries `id` (trash first, then closed — the same
/// order as [`read_archived`]), acquire the per-archive-path flock for it,
/// and return the last record for `id` read under that lock. This is the
/// locking-side fix for the direct-JSON mutators: they do not snapshot
/// the record OUTSIDE the flock, so two processes cannot derive
/// corrected records from different snapshots and overwrite each other.
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when no archive log carries a record for
/// `id`; [`ArchiveError::Io`] on filesystem errors.
pub fn read_archived_for(vault: &Vault, id: &str) -> Result<ArchivedLockedRead, ArchiveError> {
    let path = resolve_log_path_for_id(vault, id)?;
    let lock = crate::edit_batch::lock_archive_path(vault, &path).map_err(ArchiveError::Io)?;
    // A concurrent DELETE may have committed (trash copy under
    // the closed flock) between our unlocked resolve and this lock, so the
    // resolved path can be stale — the record now lives in the trash log.
    // Re-resolve WHILE holding the lock: the delete's commit (its trash
    // append) needs the same flock, so the resolution cannot change
    // mid-flight under us. If the record moved, switch to the trash log so
    // this mutation targets the copy a trash-first read would actually
    // surface — never a stale closed record that a delete would shadow.
    let re_resolved = resolve_log_path_for_id(vault, id)?;
    if re_resolved != path {
        // The record moved to trash between the resolve and
        // the lock (a concurrent DELETE). Every caller of this seam is a
        // mutation: refuse the deleted record outright — the sanctioned
        // reversal is `restore`.
        if is_trash_log(&re_resolved) {
            return Err(ArchiveError::Trashed(id.to_string()));
        }
        let lock =
            crate::edit_batch::lock_archive_path(vault, &re_resolved).map_err(ArchiveError::Io)?;
        let record = read_archived_locked(vault, &re_resolved, id)?;
        return Ok(ArchivedLockedRead {
            _lock: lock,
            path: re_resolved,
            record,
        });
    }
    // The record already lives in the trash log — refuse the
    // mutation (deletion is terminal; `restore` is the reversal).
    if is_trash_log(&path) {
        return Err(ArchiveError::Trashed(id.to_string()));
    }
    let record = read_archived_locked(vault, &path, id)?;
    Ok(ArchivedLockedRead {
        _lock: lock,
        path,
        record,
    })
}

/// Read the last record for `id` in `path` under an ALREADY-HELD
/// per-archive-path flock — the read-side sibling of
/// `write_archived_locked` (which appends under the same assumption).
/// The lock covers the WHOLE logical closed log (keyed on its current
/// file), so the read folds every segment of that log; a path outside any
/// closed log (a trash log) is read per file. No lock is acquired here;
/// callers that hold no lock must go through [`read_archived_for`].
/// `vault` is accepted for interface symmetry with
/// `write_archived_locked` and is not used by the read itself.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn read_archived_locked(
    _vault: &Vault,
    path: &Path,
    id: &str,
) -> Result<Option<Issue>, IssueError> {
    match closed_log_containing(path) {
        Some(log) => last_record_in_log(&log, id),
        None => last_record_for(path, id),
    }
}

/// The absolute archive-log path for a bare log filename (`closed.jsonl`
/// / `trash.jsonl`) in this vault's default archive directory. Exposed
/// for the concurrency tests, which append through the same
/// serialized writer seam as every archive caller.
#[must_use]
pub fn archive_path_for_log(vault: &Vault, file: &str) -> PathBuf {
    vault.issues_dir().join(".archive").join(file)
}

/// Add a comment (or, with `reply_to`, a reply) to an **archived**
/// issue by direct JSON mutation: the effective record is parsed from
/// the log, the comment is threaded into its `comments` field, a
/// `comment added: <id>` history entry is appended, `updated_at` is
/// bumped, and the corrected record is appended with a fresh
/// canonical-line hash. No markdown round-trip — the issue stays
/// archived. The whole read-modify-append runs as one per-archive-path
/// critical section: resolve → flock → read → validate →
/// append, so a concurrent process can never derive a corrected record
/// from a stale snapshot.
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when the id is not archived; the
/// [`crate::comment::CommentError`]s of `comment_add` (`EmptyBody`,
/// `Malformed`, `ReplyNotFound`, `NestedReply`) via
/// [`ArchiveError::Issue`].
pub fn archive_comment_add(
    vault: &Vault,
    id: &str,
    body: &str,
    author: &str,
    at: &str,
    reply_to: Option<&str>,
) -> Result<crate::comment::DocComment, ArchiveError> {
    let mut locked = read_archived_for(vault, id)?;
    let Some(mut record) = locked.record.take() else {
        return Err(ArchiveError::NotFound(id.to_string()));
    };
    let comment = record
        .add_comment(body, author, at, reply_to)
        .map_err(|error| ArchiveError::Issue(IssueError::Parse(error.to_string())))?;
    // The corrected record is emitted as a delta on CLOSED logs
    // (the fold replays the same `add_comment` call — byte-identical to
    // the full corrected snapshot) or as a re-snapshot on a TRASH
    // log (trash stays full-snapshot-only).
    let line = emitted_line_for(
        &locked.path,
        id,
        at,
        &DeltaAction::CommentAdd {
            body: body.to_string(),
            author: author.to_string(),
            reply_to: reply_to.map(str::to_string),
        },
        &record,
    )?;
    append_line_impl_silent(vault, &locked.path, &[line], chrono::Utc::now())?;
    Ok(comment)
}

/// Replace an existing comment's body on an **archived** issue by direct
/// JSON mutation: the record's `comments` state is updated in place
/// ([`crate::issue::Issue::update_comment`] — id, author, and creation
/// time preserved), `comment updated: <id>` is appended to history,
/// `updated_at` is bumped, and the corrected record is appended with a
/// fresh canonical-line hash. No markdown round-trip. The whole
/// read-modify-append is one per-archive-path critical section, so a
/// concurrent process can never derive a corrected record from a stale
/// snapshot.
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when the id is not archived;
/// [`ArchiveError::Issue`] for comment errors (unknown id, empty body,
/// malformed section).
pub fn archive_comment_update(
    vault: &Vault,
    id: &str,
    comment_id: &str,
    body: &str,
    at: &str,
) -> Result<crate::comment::DocComment, ArchiveError> {
    let mut locked = read_archived_for(vault, id)?;
    let Some(mut record) = locked.record.take() else {
        return Err(ArchiveError::NotFound(id.to_string()));
    };
    let comment = record
        .update_comment(comment_id, body, at)
        .map_err(|error| ArchiveError::Issue(IssueError::Parse(error.to_string())))?;
    let line = emitted_line_for(
        &locked.path,
        id,
        at,
        &DeltaAction::CommentUpdate {
            comment_id: comment_id.to_string(),
            body: body.to_string(),
        },
        &record,
    )?;
    append_line_impl_silent(vault, &locked.path, &[line], chrono::Utc::now())?;
    Ok(comment)
}

/// Check (`done = true`) or un-check a subtask of an **archived** issue
/// by direct JSON mutation: the marker inside the record's `body` field
/// is flipped source-preservingly ([`crate::subtask::set_subtask_in_body`]),
/// the structured `subtasks` state is refreshed, the standard
/// `subtask <n> done|undone [by <actor>] [— <reason>]` history entry is
/// appended, `updated_at` is bumped, and the corrected record is
/// appended with a fresh canonical-line hash. No markdown round-trip. A
/// no-op state (the item already carries it) changes nothing
/// (`changed: false`). The whole read-modify-append is one
/// per-archive-path critical section, so a concurrent
/// process can never derive a corrected record from a stale snapshot.
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when the id is not archived;
/// [`ArchiveError::Subtask`] for index/reason errors (including a reason
/// carrying a line break, refused before the record is touched).
pub fn archive_subtask_set(
    vault: &Vault,
    id: &str,
    index: usize,
    done: bool,
    reason: Option<&str>,
    now: &str,
    actor: Option<&str>,
) -> Result<crate::subtask::SubtaskChange, ArchiveError> {
    crate::subtask::validate_reason(reason)?;
    let mut locked = read_archived_for(vault, id)?;
    let Some(mut record) = locked.record.take() else {
        return Err(ArchiveError::NotFound(id.to_string()));
    };
    let had_section = crate::subtask::has_subtask_section(&record.body);
    let (new_body, item) = crate::subtask::set_subtask_in_body(&record.body, index, done)?;
    if new_body == record.body {
        // No-op: the item already carries the requested state. Nothing is
        // appended (the flock is released on return).
        return Ok(crate::subtask::SubtaskChange {
            item,
            changed: false,
            created: false,
        });
    }
    record.body = new_body;
    record.subtasks = crate::subtask::subtasks(&record.body)
        .unwrap_or_default()
        .into_iter()
        .map(|item| crate::issue::SubtaskEntry {
            text: item.text,
            done: item.done,
        })
        .collect();
    record.updated_at = now.to_string();
    record.history.push(format!(
        "{now} {}",
        crate::subtask::history_entry(index, done, reason, actor)
    ));
    // Delta on closed logs (the fold replays the subtask toggle,
    // byte-identical), re-snapshot on trash (full-snapshot-only).
    let line = emitted_line_for(
        &locked.path,
        id,
        now,
        &DeltaAction::SubtaskSet {
            index,
            done,
            reason: reason.map(str::to_string),
            actor: actor.map(str::to_string),
        },
        &record,
    )?;
    append_line_impl_silent(vault, &locked.path, &[line], chrono::Utc::now())?;
    Ok(crate::subtask::SubtaskChange {
        item,
        changed: true,
        created: !had_section,
    })
}

/// Append a history entry to an **archived** issue by direct JSON
/// mutation: `- <at> <action>` is appended to the record's `history`
/// field, `updated_at` is bumped, and the corrected record is appended
/// with a fresh canonical-line hash. No markdown round-trip. The whole
/// read-modify-append is one per-archive-path critical section
/// so a concurrent process can never derive a corrected
/// record from a stale snapshot.
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when the id is not archived.
pub fn archive_history_append(
    vault: &Vault,
    id: &str,
    action: &str,
    at: &str,
) -> Result<(), ArchiveError> {
    crate::line_safety::validate_single_line("history action", action)?;
    let mut locked = read_archived_for(vault, id)?;
    let Some(mut record) = locked.record.take() else {
        return Err(ArchiveError::NotFound(id.to_string()));
    };
    record.updated_at = at.to_string();
    record.history.push(format!("{at} {action}"));
    // Delta on closed logs (the fold replays the history entry),
    // re-snapshot on trash (full-snapshot-only).
    let line = emitted_line_for(
        &locked.path,
        id,
        at,
        &DeltaAction::HistoryAppend {
            text: action.to_string(),
        },
        &record,
    )?;
    append_line_impl_silent(vault, &locked.path, &[line], chrono::Utc::now())?;
    Ok(())
}

/// The effective records of the closed archive (last line per id, sorted
/// by id for determinism). Trash records are excluded — deleted issues
/// leave the hierarchy, matching the pre-archive `.trash/` behavior.
/// Corrupt lines are skipped (doctor flags them).
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn closed_effective_records(vault: &Vault) -> Result<Vec<Issue>, IssueError> {
    let mut all = Vec::new();
    for log in all_closed_logs(vault) {
        all.extend(effective_records_in_log(&log)?);
    }
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all.dedup_by(|a, b| a.id == b.id);
    Ok(all)
}

/// The effective records of the trash archive (last line per id, sorted
/// by id for determinism). Deleted issues are ephemeral (the file is
/// gitignored) — the records exist so lint and the link tools can name
/// a deleted issue distinctly instead of reporting a plain dangling ref.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn trash_effective_records(vault: &Vault) -> Result<Vec<Issue>, IssueError> {
    let mut all = Vec::new();
    for path in &all_trash_archive_paths(vault) {
        all.extend(effective_records(path)?);
    }
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all.dedup_by(|a, b| a.id == b.id);
    Ok(all)
}

/// Cheap prefilter for a single-id fold: whether `line` can be a record
/// whose `id` is `id`. Every writer leads a line with the id as a plain
/// JSON string (`{"kind":"snapshot","id":"…"`, `{"kind":"delta","id":"…"`;
/// legacy v2 snapshots start `{"id":"…"`), so a different leading id
/// cannot carry `id` and skips the full parse. Any other shape —
/// whitespace, reordered keys, an escaped id — returns `true` so the
/// parser decides.
fn line_may_carry_id(line: &str, id: &str) -> bool {
    const PREFIXES: [&str; 3] = [
        r#"{"kind":"snapshot","id":""#,
        r#"{"kind":"delta","id":""#,
        r#"{"id":""#,
    ];
    for prefix in PREFIXES {
        let Some(rest) = line.strip_prefix(prefix) else {
            continue;
        };
        let value_len = id.len();
        let closes_here = rest.as_bytes().get(value_len) == Some(&b'"');
        return match rest.get(..value_len) {
            Some(value) if closes_here && !value.contains('\\') => value == id,
            _ => true,
        };
    }
    true
}

/// The last parseable record for `id` in `path`, if any. The fold: the
/// most recent snapshot for the id with every delta after it applied in
/// line order. Orphan deltas (before any snapshot for the id) and
/// unparseable lines are skipped (doctor flags them); a later snapshot
/// resets the fold chain.
fn last_record_for(path: &Path, id: &str) -> Result<Option<Issue>, IssueError> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    let mut state: Option<Issue> = None;
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() || !line_may_carry_id(line, id) {
            continue;
        }
        if let Ok(record) = parse_archive_record(&path.display().to_string(), idx + 1, line) {
            match record {
                ParsedRecord::Snapshot(parsed) if parsed.id == id => {
                    state = Some(*parsed);
                }
                ParsedRecord::Delta(delta) if delta.id == id => {
                    if let Some(issue) = state.as_mut() {
                        // Apply only when a snapshot base exists; an orphan
                        // delta (doctor-flagged) folds to nothing.
                        let _ = delta.action.apply(&delta.at, issue);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(state)
}

/// Walk every non-empty line of `log` in TOTAL order — segments ascending,
/// then the current file; line order within a file. This is the single
/// ordered line sequence every fold consumer reads through, so no second
/// ordering rule exists in the crate.
///
/// It is the INNER walker: one file is resident at a time (`read_to_string`
/// per file), so a walk is O(largest file) in memory. Consistency across
/// the whole set is [`stable_fold`]'s job, which is what every consumer
/// calls — never this directly.
fn walk_log_lines(
    log: &ClosedLog,
    mut visit: impl FnMut(&Path, usize, &str),
) -> Result<(), IssueError> {
    for path in log.paths() {
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            visit(&path, idx + 1, line);
        }
    }
    Ok(())
}

/// The identity of a log's file set: its sealed segment names plus the
/// current file's `(length, modified)`. Deliberately cheap — one directory
/// listing and one stat.
fn log_stamp(current: &Path) -> (Vec<String>, Option<(u64, Option<u128>)>) {
    let mut segments: Vec<String> = Vec::new();
    if let Some(dir) = current.parent()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name != CLOSED_LOG_NAME && is_segment_name(&name) {
                segments.push(name);
            }
        }
    }
    segments.sort();
    let current_meta = fs::metadata(current).ok().map(|meta| {
        let modified = meta
            .modified()
            .ok()
            .and_then(|stamp| stamp.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_nanos());
        (meta.len(), modified)
    });
    (segments, current_meta)
}

/// The log set as it stands on disk now — what each fold attempt runs
/// against. A log whose files have all vanished falls back to the bare
/// current path (a fold over nothing, which is the truth).
fn closed_log_for(current: &Path) -> ClosedLog {
    current
        .parent()
        .and_then(|dir| closed_log_in(dir).0)
        .unwrap_or_else(|| ClosedLog {
            current: current.to_path_buf(),
            segments: Vec::new(),
        })
}

/// How many stable-fold attempts run before the read is refused. A seal is
/// rare; three consecutive seals landing inside three consecutive fold
/// windows is a burst, and the caller can retry.
const STABLE_FOLD_ATTEMPTS: usize = 3;

/// Run one ordered fold of `log` against a **stable** view of the log set.
///
/// A seal commits by renaming new segments into the directory and only
/// THEN rewriting the current file. A reader whose listing predates the seal
/// and whose current-file read postdates it would see the new remainder
/// without the records the seal moved out — a *gap*, not the duplicate
/// superset the commit order gives a reader that starts after the seal. So
/// each attempt:
///
/// 1. samples the set's stamp (segment names + current `(length, modified)`)
///    — **before** the discovery, so a seal landing in that window is
///    caught too;
/// 2. discovers the log from disk (a caller's stale `ClosedLog` is simply
///    replaced);
/// 3. runs `fold` into its OWN accumulator;
/// 4. samples the stamp again and returns the accumulator only when it is
///    unchanged.
///
/// A changed stamp discards the accumulator and runs again: the visitor is
/// applied exactly once per accepted attempt, and memory stays
/// O(largest file) plus the accumulator — never the whole log set. When
/// every attempt is disturbed, the read is REFUSED rather than returning a
/// possibly-mixed view; the caller retries.
///
/// # Errors
///
/// The fold's own error, or an I/O error when the set never held still for
/// [`STABLE_FOLD_ATTEMPTS`] attempts.
fn stable_fold<T, E>(
    log: &ClosedLog,
    mut fold: impl FnMut(&ClosedLog) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<std::io::Error>,
{
    for _attempt in 0..STABLE_FOLD_ATTEMPTS {
        let before = log_stamp(&log.current);
        let view = closed_log_for(&log.current);
        let result = fold(&view)?;
        if log_stamp(&log.current) == before {
            return Ok(result);
        }
    }
    Err(E::from(std::io::Error::other(format!(
        "the archive log set at {} changed under {STABLE_FOLD_ATTEMPTS} consecutive fold \
         attempts; refusing to return a possibly-mixed view — retry",
        log.current.display()
    ))))
}

/// The effective record for `id` in `log`: the last snapshot for the id in
/// total order with every delta after it applied. This is the log-set form
/// of [`last_record_for`] — "last line wins" generalises to
/// **last-line-in-total-order-wins**. Orphan deltas and unparseable lines
/// are skipped (doctor flags them); a later snapshot resets the chain.
fn last_record_in_log(log: &ClosedLog, id: &str) -> Result<Option<Issue>, IssueError> {
    stable_fold(log, |view| {
        let mut state: Option<Issue> = None;
        walk_log_lines(view, |path, line_no, line| {
            if !line_may_carry_id(line, id) {
                return;
            }
            if let Ok(record) = parse_archive_record(&path.display().to_string(), line_no, line) {
                match record {
                    ParsedRecord::Snapshot(parsed) if parsed.id == id => {
                        state = Some(*parsed);
                    }
                    ParsedRecord::Delta(delta) if delta.id == id => {
                        if let Some(issue) = state.as_mut() {
                            // Apply only when a snapshot base exists; an
                            // orphan delta (doctor-flagged) folds to nothing.
                            let _ = delta.action.apply(&delta.at, issue);
                        }
                    }
                    _ => {}
                }
            }
        })?;
        Ok(state)
    })
}

/// The effective record for `id` across one logical closed log — the
/// cross-segment fold [`crate::target`] resolves an archived id through.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn effective_record_in_log(log: &ClosedLog, id: &str) -> Result<Option<Issue>, IssueError> {
    last_record_in_log(log, id)
}

/// Every effective record of one logical closed log (the fold across the
/// whole set): the last snapshot per id, with every delta after it applied
/// in total order. Output is sorted by id.
fn effective_records_in_log(log: &ClosedLog) -> Result<Vec<Issue>, IssueError> {
    stable_fold(log, |view| {
        let mut records: std::collections::BTreeMap<String, Issue> =
            std::collections::BTreeMap::new();
        walk_log_lines(view, |path, line_no, line| {
            if let Ok(record) = parse_archive_record(&path.display().to_string(), line_no, line) {
                match record {
                    ParsedRecord::Snapshot(parsed) => {
                        // Last-line-in-total-order-wins for snapshots:
                        // `insert` returns the superseded record, dropped.
                        let _ = records.insert(parsed.id.clone(), *parsed);
                    }
                    ParsedRecord::Delta(delta) => {
                        if let Some(issue) = records.get_mut(&delta.id) {
                            let _ = delta.action.apply(&delta.at, issue);
                        }
                    }
                }
            }
        })?;
        Ok(records.into_values().collect())
    })
}

/// Every effective record in one archive file (the fold): the last
/// snapshot per id, with every delta after it applied in line order.
/// Unparseable lines and orphan deltas are skipped (doctor flags them).
/// A later snapshot resets the chain. Output is sorted by id; for a pure
/// snapshot log this is byte-identical to the earlier `insert`-based
/// last-line-wins walk. Trash-only (trash is never segmented).
fn effective_records(path: &Path) -> Result<Vec<Issue>, IssueError> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path)?;
    let mut records: std::collections::BTreeMap<String, Issue> = std::collections::BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(record) = parse_archive_record(&path.display().to_string(), idx + 1, line) {
            match record {
                ParsedRecord::Snapshot(parsed) => {
                    // Last-line-wins for snapshots: `insert` returns the
                    // superseded record, which is deliberately dropped.
                    let _ = records.insert(parsed.id.clone(), *parsed);
                }
                ParsedRecord::Delta(delta) => {
                    if let Some(issue) = records.get_mut(&delta.id) {
                        let _ = delta.action.apply(&delta.at, issue);
                    }
                }
            }
        }
    }
    Ok(records.into_values().collect())
}

/// One record (or one atomic append batch) that could not be brought
/// under `archive.segment.max_bytes` without splitting it.
///
/// A JSONL line is indivisible and an append batch is one atomic write,
/// so the file holding it legitimately exceeds the bound: never split,
/// never truncated. Every occurrence is reported in the seal's
/// [`SealReport`]; a single *record* over the bound is additionally
/// reported by [`ArchiveFindingKind::SegmentOverflow`] on the structural
/// scan, wherever it sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentOverflow {
    /// The file that exceeds the bound.
    pub path: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
    /// The bound it exceeded.
    pub bound: u64,
    /// The record ids it carries.
    pub record_ids: Vec<String>,
}

/// The outcome of one seal: which ordered segments were created and which
/// lines moved out of the current file.
///
/// A seal changes no effective record, so it emits no journal operation.
/// The repair path (`doctor fix --only archive`) consumes the report to say
/// what it sealed; the archive observability rows are the second consumer
/// this shape exists for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct SealReport {
    /// The logical log (its current file path).
    pub log: PathBuf,
    /// The UTC month of the seal, `YYYY-MM` — the segment period.
    pub period: String,
    /// The ordinal of each created segment, in creation order.
    pub ordinals: Vec<u32>,
    /// The created segment files, in fold order.
    pub files: Vec<PathBuf>,
    /// The lines moved out of the current file.
    pub lines: usize,
    /// The bytes moved out of the current file.
    pub bytes: u64,
    /// The records (or batches) that exceed the bound, isolated and
    /// reported rather than split.
    pub overflow: Vec<SegmentOverflow>,
}

impl SealReport {
    /// An empty report for `log` in `period`.
    fn empty(log: &Path, period: &str) -> Self {
        Self {
            log: log.to_path_buf(),
            period: period.to_string(),
            ordinals: Vec::new(),
            files: Vec::new(),
            lines: 0,
            bytes: 0,
            overflow: Vec::new(),
        }
    }

    /// Whether the seal created at least one segment.
    #[must_use]
    pub const fn sealed_anything(&self) -> bool {
        !self.files.is_empty()
    }
}

/// One validated line of a closed log: the text, its record id, and its
/// on-disk size including the terminating newline.
struct LineEntry<'a> {
    /// The line, without its newline.
    line: &'a str,
    /// The record id the line folds onto (snapshot or delta).
    id: String,
    /// `line.len() + 1` — what the line costs in a file.
    bytes: u64,
}

/// Whether `path` is a logical log's current (append-target) file. Only
/// the current file rotates: a segment is never appended to or re-chunked,
/// and [`CLOSED_LOG_NAME`] is the one name every closed log's append target
/// carries.
fn is_closed_current(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()) == Some(CLOSED_LOG_NAME)
}

/// The `YYYY-MM` period of a seal — the UTC month of the seal, never of
/// the records inside — clamped so the fold's primary key can never move
/// **backwards**.
///
/// A clock rollback (VM snapshot restore, a vault written from two
/// machines with skewed clocks) would otherwise emit a period older than a
/// segment already on disk; that segment would sort after the new one, and
/// every later delta would become an orphan. The clamp makes a backward
/// clock harmless: the seal simply continues the newest month present.
fn seal_period(path: &Path, now: chrono::DateTime<chrono::Utc>) -> String {
    let now_period = now.format("%Y-%m").to_string();
    match newest_segment_period(path) {
        Some(newest) => newest.max(now_period),
        None => now_period,
    }
}

/// The newest `YYYY-MM` period among the segments already in `path`'s
/// directory. Fixed-width, zero-padded names make lexicographic order
/// chronological order.
fn newest_segment_period(path: &Path) -> Option<String> {
    let dir = path.parent()?;
    let mut newest: Option<String> = None;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_segment_name(&name) {
                continue;
            }
            // `closed-` + `YYYY-MM` — the period slice of a valid name.
            let period = name[SEGMENT_PREFIX.len()..SEGMENT_PREFIX.len() + 7].to_string();
            newest = Some(match newest {
                Some(current) => current.max(period),
                None => period,
            });
        }
    }
    newest
}

/// Validate every non-empty line of `text` as an archive record and
/// collect it with its id and byte cost. A corrupt line is a loud error
/// (empty lines are tolerated append artifacts).
fn parse_line_entries<'a>(
    vault: &Vault,
    path: &Path,
    text: &'a str,
) -> Result<Vec<LineEntry<'a>>, ArchiveError> {
    let display = crate::graph::vault_relative_path(vault, path);
    let mut entries = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let id = match parse_archive_record(&display, idx + 1, line)? {
            ParsedRecord::Snapshot(parsed) => parsed.id,
            ParsedRecord::Delta(delta) => delta.id,
        };
        entries.push(LineEntry {
            line,
            id,
            bytes: u64::try_from(line.len()).unwrap_or(u64::MAX) + 1,
        });
    }
    Ok(entries)
}

/// Pack whole lines into chunks of at most `bound` bytes, never splitting
/// a line: `(start, end, bytes)` index ranges over `entries`.
///
/// Greedy from the oldest line. A single line larger than the bound is
/// isolated in its own chunk — a record larger than the bound has no
/// smaller representation.
fn chunk_entries(entries: &[LineEntry<'_>], bound: u64) -> Vec<(usize, usize, u64)> {
    let mut chunks: Vec<(usize, usize, u64)> = Vec::new();
    let mut start = 0usize;
    let mut bytes = 0u64;
    for (idx, entry) in entries.iter().enumerate() {
        if idx > start && bytes.saturating_add(entry.bytes) > bound {
            chunks.push((start, idx, bytes));
            start = idx;
            bytes = 0;
        }
        bytes = bytes.saturating_add(entry.bytes);
    }
    if start < entries.len() {
        chunks.push((start, entries.len(), bytes));
    }
    chunks
}

/// The next free ordinal in `period`: `max(existing) + 1`, 1-based.
///
/// Ordinals are derived from the directory, so a restart mid-month
/// continues the sequence, and the fixed three-digit width keeps
/// lexicographic order equal to numeric order.
fn next_segment_ordinal(path: &Path, period: &str) -> Result<u32, ArchiveError> {
    let dir = path
        .parent()
        .ok_or_else(|| ArchiveError::Io(std::io::Error::other("archive path has no parent")))?;
    let prefix = format!("{SEGMENT_PREFIX}{period}-");
    let mut max = 0u32;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_segment_name(&name) || !name.starts_with(&prefix) {
                continue;
            }
            let digits = &name[prefix.len()..prefix.len() + 3];
            if let Ok(ordinal) = digits.parse::<u32>() {
                max = max.max(ordinal);
            }
        }
    }
    Ok(max + 1)
}

/// fsync a directory so the renames it received are durable in an order.
///
/// **What this establishes:** once this returns, a power loss cannot leave
/// a later rename visible while an earlier one is missing — which is
/// exactly what the seal's chunk-before-current ordering needs, because a
/// rename is only durable when its parent directory entry is. Combined
/// with [`crate::edit_batch::write_atomic_prefixed`]'s own `sync_all` on
/// the file, that is the seal's durability argument.
///
/// **What it does not establish:** power-loss ordering where this call is
/// not taken — `EINVAL` / `ENOTSUP` on Unix, and every non-Unix target.
/// The non-Unix arm is a deliberate trade, not a platform impossibility:
/// Windows reaches the primitive through
/// `std::os::windows::fs::OpenOptionsExt::custom_flags` with
/// `FILE_FLAG_BACKUP_SEMANTICS`, followed by `sync_all` on the handle. That
/// flag is not re-exported by std, so taking the path means a `windows-sys`
/// (or `windows`) dependency, or a hand-declared constant. Until that trade
/// is revisited, non-Unix gets **process-crash ordering only** — what the
/// seal proved before this landed. The two are not the same claim, and the
/// code does not pretend they are.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    match fs::File::open(dir) {
        Ok(handle) => match handle.sync_all() {
            Ok(()) => Ok(()),
            // A filesystem that refuses a directory fsync is not an error:
            // the guarantee degrades to the process-crash ordering below.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
                ) =>
            {
                Ok(())
            }
            // A genuine permission failure still surfaces.
            Err(error) => Err(error),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the signature is the platform-neutral durability seam; the non-Unix arm is a documented no-op"
)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    let _ = dir;
    // NO directory durability on non-Unix, as a DELIBERATE trade — not
    // because the platform forbids it. Windows can fsync a directory
    // through `OpenOptionsExt::custom_flags(FILE_FLAG_BACKUP_SEMANTICS)`
    // plus `sync_all` on the handle; std does not re-export that flag, so
    // taking the path means a `windows-sys` (or `windows`) dependency, or
    // a hand-declared constant. Until that is worth its weight, this arm
    // is a documented no-op, and the seal guarantees **process-crash
    // ordering only** on non-Unix — exactly as it did before the directory
    // fsyncs landed. Letting a refused directory OPEN fail the append is
    // the outcome this arm exists to prevent: it broke every archive write
    // on both shipped Windows targets.
    Ok(())
}

/// One seal's deterministic layout: the period, the chunk boundaries, how
/// many leading chunks become segments, and where the current file's
/// remainder starts. [`seal_entries`] writes it; [`plan_seal`] describes it.
/// One layout function means a `--dry-run` cannot promise a different seal
/// from the run it plans.
struct SealLayout {
    /// The UTC month (clamped) the segments are named for.
    period: String,
    /// `(start, end, bytes)` per chunk, in file order.
    chunks: Vec<(usize, usize, u64)>,
    /// How many leading chunks become segments.
    seal_count: usize,
    /// Index of the first entry the current file keeps.
    keep_from: usize,
    /// The first ordinal this seal may use in `period`.
    first_ordinal: u32,
    /// The segment paths the seal creates, in creation order.
    segments: Vec<PathBuf>,
}

/// Compute the layout a seal of `path` performs against `entries`.
///
/// Never fails for capacity: when a month's three-digit ordinals run out,
/// the layout seals what the name space holds and leaves the rest in the
/// current file. The caller's over-bound check reports that degraded state,
/// so a record is never refused, split or lost for size.
fn seal_layout(
    path: &Path,
    entries: &[LineEntry<'_>],
    bound: u64,
    now: chrono::DateTime<chrono::Utc>,
    reserve_bytes: u64,
) -> Result<SealLayout, ArchiveError> {
    let dir = path
        .parent()
        .ok_or_else(|| ArchiveError::Io(std::io::Error::other("archive path has no parent")))?;
    let period = seal_period(path, now);
    let chunks = chunk_entries(entries, bound);
    // The trailing chunk stays as the current file when there is no
    // pending write (the migration case) or when that write still fits
    // beside it; otherwise it is sealed too and the current starts empty.
    let keep_last = match chunks.last() {
        Some((_, _, bytes)) => reserve_bytes == 0 || bytes.saturating_add(reserve_bytes) <= bound,
        None => true,
    };
    let wanted = if keep_last {
        chunks.len().saturating_sub(1)
    } else {
        chunks.len()
    };
    let first_ordinal = next_segment_ordinal(path, &period)?;
    // Ordinal exhaustion DEGRADES, it does not fail: a size bound is never a
    // reason to refuse a write or to leave a record out of the log. What the
    // three-digit name space can hold is sealed; everything else stays in
    // the current file, which the caller writes over the bound and reports
    // as an overflow. A wrapped name is never produced.
    let available = usize::try_from(1000u32.saturating_sub(first_ordinal)).unwrap_or(usize::MAX);
    let seal_count = wanted.min(available);
    let keep_from = if seal_count < chunks.len() {
        chunks[seal_count].0
    } else {
        entries.len()
    };
    let mut segments = Vec::with_capacity(seal_count);
    for index in 0..seal_count {
        let ordinal = first_ordinal + u32::try_from(index).unwrap_or(u32::MAX);
        let segment = dir.join(format!(
            "{SEGMENT_PREFIX}{period}-{ordinal:03}{JSONL_SUFFIX}"
        ));
        if segment.exists() {
            return Err(ArchiveError::Io(std::io::Error::other(format!(
                "refusing to overwrite the existing segment {} — ordinal allocation is \
                 max(existing) + 1 under the log's lock, so this name space is corrupt",
                segment.display()
            ))));
        }
        segments.push(segment);
    }
    Ok(SealLayout {
        period,
        chunks,
        seal_count,
        keep_from,
        first_ordinal,
        segments,
    })
}

/// Write the segments of one seal and report what moved.
///
/// **The ordering is load-bearing.** Every chunk is written, fsynced and
/// renamed, and the directory is fsynced, BEFORE the caller replaces the
/// current file (which is itself temp+fsync+rename, then a second directory
/// fsync) — and the current is never truncated. A process crash between the
/// last chunk rename and the current rewrite, or two writers racing,
/// therefore leaves a duplicate SUPERSET with identical records, and
/// because the current file is last in the fold order its copies win: the
/// effective fold is unchanged, and a re-run converges. With the directory
/// fsyncs the same holds across a power loss where they are taken (Unix);
/// see [`sync_dir`] for the deliberate non-Unix trade.
///
/// Returns the report and the index of the first line kept in the current
/// file (`entries.len()` when the seal consumed all of it). `reserve_bytes`
/// is the size of an append that is about to land in the current: the
/// trailing chunk stays as the current only when it still fits with that
/// write.
fn seal_entries(
    path: &Path,
    entries: &[LineEntry<'_>],
    bound: u64,
    now: chrono::DateTime<chrono::Utc>,
    reserve_bytes: u64,
) -> Result<(SealReport, usize), ArchiveError> {
    let dir = path
        .parent()
        .ok_or_else(|| ArchiveError::Io(std::io::Error::other("archive path has no parent")))?;
    let layout = seal_layout(path, entries, bound, now, reserve_bytes)?;
    let mut report = SealReport::empty(path, &layout.period);
    if layout.seal_count == 0 {
        return Ok((report, layout.keep_from));
    }
    for (index, (start, end, bytes)) in layout.chunks.iter().take(layout.seal_count).enumerate() {
        let segment = &layout.segments[index];
        let mut text = String::with_capacity(usize::try_from(*bytes).unwrap_or(0));
        for entry in &entries[*start..*end] {
            text.push_str(entry.line);
            text.push('\n');
        }
        crate::edit_batch::write_atomic_prefixed(segment, &text, "nask-archive")?;
        if *bytes > bound {
            report.overflow.push(SegmentOverflow {
                path: segment.clone(),
                bytes: *bytes,
                bound,
                record_ids: entries[*start..*end]
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect(),
            });
        }
        report
            .ordinals
            .push(layout.first_ordinal + u32::try_from(index).unwrap_or(u32::MAX));
        report.lines += end - start;
        report.bytes += bytes;
        report.files.push(segment.clone());
    }
    // The chunk renames must be durable BEFORE the caller replaces the
    // current file, or a power loss could keep the current's replacement
    // and lose a chunk only it still held.
    sync_dir(dir)?;
    Ok((report, layout.keep_from))
}

/// Seal the closed log whose current file is `path`: pack its whole lines
/// into ordered `closed-<YYYY>-<MM>-<NNN>.jsonl` segments of at most
/// `archive.segment.max_bytes`, leaving the trailing remainder in the
/// current file.
///
/// The append seam calls the same core automatically (see
/// `append_archive_line_impl`); this entry point is the deterministic
/// one — `now` is the seal's UTC period, clamped so a clock cannot move
/// the fold backwards. The repair path (`doctor fix --only archive`) calls
/// it for a log that arrived over the bound; [`plan_seal`] is the read-only
/// form of the same layout.
///
/// Ordinal exhaustion is not an error here: the seal creates what the
/// month's name space holds, leaves the rest in the current file, and
/// reports the over-bound remainder through [`SealReport::overflow`].
///
/// # Errors
///
/// [`ArchiveError::Usage`] when `path` is not a logical log's current
/// file (a segment is never appended to or re-chunked, and its own path is
/// not the lock key);
/// [`ArchiveError::Config`] when the archive config does not load;
/// [`ArchiveError::InvalidRecord`] on a corrupt pre-existing line;
/// [`ArchiveError::Io`] on filesystem errors.
pub fn seal_log(
    vault: &Vault,
    path: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<SealReport, ArchiveError> {
    if !is_closed_current(path) {
        return Err(ArchiveError::Usage(format!(
            "a seal addresses the logical log's current file ({CLOSED_LOG_NAME}), not {}",
            path.display()
        )));
    }
    let bound = vault
        .archive_config()
        .map_err(|error| ArchiveError::Config(error.to_string()))?
        .segment_max_bytes;
    let period = seal_period(path, now);
    if bound == 0 {
        return Ok(SealReport::empty(path, &period));
    }
    let dir = path
        .parent()
        .ok_or_else(|| ArchiveError::Io(std::io::Error::other("archive path has no parent")))?;
    let _lock = crate::edit_batch::lock_archive_path(vault, path)?;
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let entries = parse_line_entries(vault, path, &text)?;
    if entries.is_empty() {
        return Ok(SealReport::empty(path, &period));
    }
    let (mut report, keep_from) = seal_entries(path, &entries, bound, now, 0)?;
    if report.sealed_anything() {
        // The current file is replaced LAST, after every chunk is durable:
        // it is never absent and never truncated.
        let mut remainder = String::new();
        for entry in &entries[keep_from..] {
            remainder.push_str(entry.line);
            remainder.push('\n');
        }
        crate::edit_batch::write_atomic_prefixed(path, &remainder, "nask-archive")?;
        sync_dir(dir)?;
    }
    // Whatever stayed in the current file is its new content. When that
    // alone exceeds the bound — one oversized trailing record, or a seal
    // degraded by the ordinal ceiling — the report names it; a caller that
    // only reads `files`/`bytes` would otherwise miss the breach.
    let remainder_bytes = entries[keep_from..]
        .iter()
        .fold(0u64, |total, entry| total.saturating_add(entry.bytes));
    if remainder_bytes > bound {
        report.overflow.push(SegmentOverflow {
            path: path.to_path_buf(),
            bytes: remainder_bytes,
            bound,
            record_ids: entries[keep_from..]
                .iter()
                .map(|entry| entry.id.clone())
                .collect(),
        });
    }
    Ok(report)
}

/// What a seal of one log would do, computed without writing anything.
///
/// [`seal_log`] performs exactly this layout, so a `doctor --fix --dry-run`
/// plan states what the real run will do rather than an approximation of
/// it. `files`/`ordinals`/`lines`/`bytes` describe the segments the seal
/// would create; the `remainder_*` fields describe what stays in the
/// current file; `overflow` names every record (or remainder) that would
/// still exceed the bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealPlan {
    /// The logical log's current file.
    pub log: PathBuf,
    /// The UTC month (clamped) the segments would be named for.
    pub period: String,
    /// The bound in force; `0` disables rotation, and then the plan is empty.
    pub bound: u64,
    /// The segment files the seal would create, in creation order.
    pub files: Vec<PathBuf>,
    /// Their ordinals, in creation order.
    pub ordinals: Vec<u32>,
    /// The lines that would move out of the current file.
    pub lines: usize,
    /// The bytes that would move out of the current file.
    pub bytes: u64,
    /// The lines that would stay in the current file.
    pub remainder_lines: usize,
    /// The bytes that would stay in the current file.
    pub remainder_bytes: u64,
    /// The records (or remaining lines) that would still exceed the bound.
    pub overflow: Vec<SegmentOverflow>,
}

impl SealPlan {
    /// An empty plan for `log` in `period`.
    fn empty(log: &Path, period: &str, bound: u64) -> Self {
        Self {
            log: log.to_path_buf(),
            period: period.to_string(),
            bound,
            files: Vec::new(),
            ordinals: Vec::new(),
            lines: 0,
            bytes: 0,
            remainder_lines: 0,
            remainder_bytes: 0,
            overflow: Vec::new(),
        }
    }

    /// Whether the plan would create at least one segment.
    #[must_use]
    pub const fn seals_anything(&self) -> bool {
        !self.files.is_empty()
    }
}

/// Plan the seal [`seal_log`] would perform on `path`, WITHOUT writing.
///
/// The plan and the run share one layout function, so they cannot drift; the
/// only difference is that this entry point does not take the log's lock
/// and writes nothing. A dry run is advisory: the real run re-derives the
/// layout under the lock.
///
/// # Errors
///
/// [`ArchiveError::Usage`] when `path` is not a log's current file;
/// [`ArchiveError::Config`] when the archive config does not load;
/// [`ArchiveError::InvalidRecord`] on a corrupt pre-existing line;
/// [`ArchiveError::Io`] on filesystem errors.
pub fn plan_seal(
    vault: &Vault,
    path: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<SealPlan, ArchiveError> {
    if !is_closed_current(path) {
        return Err(ArchiveError::Usage(format!(
            "a seal addresses the logical log's current file ({CLOSED_LOG_NAME}), not {}",
            path.display()
        )));
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    plan_seal_text(vault, path, &text, now)
}

/// Plan [`seal_log`]'s layout for `text` as `path`'s content, WITHOUT
/// writing.
///
/// [`plan_seal`] is the file-reading form. The repair plan passes the
/// current file's projected post-compaction text, because the run compacts
/// before it seals: planning against the file as it stands would name a
/// layout the run never creates.
///
/// # Errors
///
/// [`ArchiveError::Usage`] when `path` is not a log's current file;
/// [`ArchiveError::Config`] when the archive config does not load;
/// [`ArchiveError::InvalidRecord`] on a corrupt line in `text`;
/// [`ArchiveError::Io`] on filesystem errors.
pub(crate) fn plan_seal_text(
    vault: &Vault,
    path: &Path,
    text: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<SealPlan, ArchiveError> {
    if !is_closed_current(path) {
        return Err(ArchiveError::Usage(format!(
            "a seal addresses the logical log's current file ({CLOSED_LOG_NAME}), not {}",
            path.display()
        )));
    }
    let bound = vault
        .archive_config()
        .map_err(|error| ArchiveError::Config(error.to_string()))?
        .segment_max_bytes;
    let period = seal_period(path, now);
    if bound == 0 {
        return Ok(SealPlan::empty(path, &period, bound));
    }
    let entries = parse_line_entries(vault, path, text)?;
    if entries.is_empty() {
        return Ok(SealPlan::empty(path, &period, bound));
    }
    let layout = seal_layout(path, &entries, bound, now, 0)?;
    let mut plan = SealPlan::empty(path, &layout.period, bound);
    plan.files.clone_from(&layout.segments);
    for (index, (start, end, bytes)) in layout.chunks.iter().take(layout.seal_count).enumerate() {
        plan.ordinals
            .push(layout.first_ordinal + u32::try_from(index).unwrap_or(u32::MAX));
        plan.lines += end - start;
        plan.bytes += bytes;
        if *bytes > bound {
            plan.overflow.push(SegmentOverflow {
                path: layout.segments[index].clone(),
                bytes: *bytes,
                bound,
                record_ids: entries[*start..*end]
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect(),
            });
        }
    }
    plan.remainder_lines = entries.len() - plan.lines;
    plan.remainder_bytes = entries[layout.keep_from..]
        .iter()
        .fold(0u64, |total, entry| total.saturating_add(entry.bytes));
    if plan.remainder_bytes > bound {
        plan.overflow.push(SegmentOverflow {
            path: path.to_path_buf(),
            bytes: plan.remainder_bytes,
            bound,
            record_ids: entries[layout.keep_from..]
                .iter()
                .map(|entry| entry.id.clone())
                .collect(),
        });
    }
    Ok(plan)
}

/// The record id of one incoming line, when it parses. Used only to name
/// the records an overflow report isolates; a line that does not parse is
/// reported by the next append's validation, not here.
fn incoming_record_id(line: &str) -> Option<String> {
    match parse_archive_record("<incoming>", 1, line) {
        Ok(ParsedRecord::Snapshot(parsed)) => Some(parsed.id),
        Ok(ParsedRecord::Delta(delta)) => Some(delta.id),
        Err(_) => None,
    }
}

/// Append one or more records to an archive file, creating the file and
/// its directory as needed. The write is **validated-temp-plus-rename**
/// serialized under a per-archive-path flock: the full new
/// content (existing text plus the appended lines) is written to a temp
/// file in the same directory, then atomically renamed over the log —
/// a crash or failed write can never leave a partial record, the log is
/// never silently truncated, and a corrupt pre-existing line is rejected
/// loudly instead of being silently dropped (the rewritten log is valid
/// JSONL by construction). The flock makes the read-validate-rewrite a
/// single critical section shared by every process on the vault (CLI and
/// MCP alike), so two concurrent appenders can never both rename over the
/// same old log and drop the other's record. Lock files land in the
/// git-ignored `.nask/locks/` (the same path-keyed flock machinery the
/// batch editor and issue writer use).
///
/// The caller's write happens inside the same critical section: the lock
/// is acquired before the pre-existing content is read, so a caller that
/// located its record by reading the log (e.g. [`write_archived`]) cannot
/// mutate a log that changed since its read — the mutation and the append
/// are one serialized read-modify-rename.
///
/// The **seal** runs inside that same critical section, before the write,
/// so the byte bound is an invariant of the seam rather than a state a
/// caller must remember to check.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors;
/// [`ArchiveError::InvalidRecord`] when a pre-existing line does not
/// parse as an issue record;
/// [`ArchiveError::Config`] when the archive config does not load or a
/// month's segment ordinals are exhausted.
fn append_line(
    vault: &Vault,
    path: &Path,
    lines: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<SealReport>, ArchiveError> {
    let _lock = crate::edit_batch::lock_archive_path(vault, path)?;
    append_line_impl(vault, path, lines, now)
}

/// The one line a completed over-bound write says out loud.
///
/// Every production seam discards the [`SealReport`], so without this the
/// silent state would be the default: an append that lands over the bound
/// (an indivisible record, an atomic batch, or a seal degraded at the
/// month's ordinal ceiling) would be visible only to a caller that reads
/// the report — and none does. The record is always kept whole; the file is
/// what breaches the bound, and this says so with both numbers and the
/// remedy.
fn over_bound_warning(path: &str, bytes: u64, bound: u64) -> String {
    format!(
        "nask: {path} is {bytes} bytes, over the {bound}-byte archive.segment.max_bytes bound; the record was kept whole (nothing was split or dropped). Raise archive.segment.max_bytes (or set it to 0), or seal the log once an ordinal is free"
    )
}

/// Append through [`append_line`] and discard the seal report — the
/// mutation seams that do not surface it (a close, a delta append, trash
/// compaction). Discarding the report does NOT make an over-bound write
/// silent: [`append_line_impl`] warns on stderr when a write lands over
/// the bound.
fn append_line_silent(
    vault: &Vault,
    path: &Path,
    lines: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), ArchiveError> {
    append_line(vault, path, lines, now).map(|_report| ())
}

/// The shared fallback entry point for the concurrency tests:
/// the validated read-validate-rewrite core, with the caller already
/// holding the per-archive-path flock. Not a public-domain API — the
/// serialized gateway is
/// [`crate::edit_batch::append_archive_line`], which acquires the lock.
pub(crate) fn append_archive_line_impl(
    vault: &Vault,
    path: &Path,
    lines: &[String],
) -> Result<Option<SealReport>, ArchiveError> {
    append_line_impl(vault, path, lines, chrono::Utc::now())
}

/// The locked [`append_line_impl`] with the seal report discarded — the
/// callers that already hold the per-archive-path flock and do not
/// surface the report. The over-bound warning still fires; only the
/// structured report is dropped.
fn append_line_impl_silent(
    vault: &Vault,
    path: &Path,
    lines: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), ArchiveError> {
    append_line_impl(vault, path, lines, now).map(|_report| ())
}

/// The validated read-validate-rewrite core. The caller holds the
/// per-archive-path flock; no lock is acquired here so
/// [`write_archived`] can keep its resolve-and-append under ONE
/// critical section without a nested (deadlocking) acquire.
///
/// **The seal runs here, before the write, under that same lock.** When
/// the current content plus the incoming lines would exceed
/// `archive.segment.max_bytes`, the oldest whole lines move into ordered
/// segments first, and the file the write lands in is at or under the
/// bound. A record (or one atomic batch) that alone exceeds the bound is
/// isolated in the current file and reported, never split, never
/// truncated.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors;
/// [`ArchiveError::InvalidRecord`] when a pre-existing line does not
/// parse as an issue record;
/// [`ArchiveError::Config`] when the archive config does not load or a
/// month's segment ordinals are exhausted.
fn append_line_impl(
    vault: &Vault,
    path: &Path,
    lines: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<SealReport>, ArchiveError> {
    let dir = path
        .parent()
        .ok_or_else(|| ArchiveError::Io(std::io::Error::other("archive path has no parent")))?;
    fs::create_dir_all(dir)?;
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    // Validated JSONL: a corrupt pre-existing line is a loud error, not
    // a silent drop. Both snapshot and delta records validate; empty
    // lines are tolerated (append artifacts).
    let entries = parse_line_entries(vault, path, &existing)?;
    let existing_bytes = entries
        .iter()
        .fold(0u64, |total, entry| total.saturating_add(entry.bytes));
    let incoming_bytes = lines.iter().fold(0u64, |total, line| {
        total.saturating_add(u64::try_from(line.len()).unwrap_or(u64::MAX) + 1)
    });

    // The seal: closed logs only (trash stays one file), rotation enabled,
    // and this write would take the file past the bound.
    let bound = if is_closed_current(path) {
        vault
            .archive_config()
            .map_err(|error| ArchiveError::Config(error.to_string()))?
            .segment_max_bytes
    } else {
        0
    };
    let mut report: Option<SealReport> = None;
    let mut keep_from = 0usize;
    if bound > 0 && !entries.is_empty() && existing_bytes.saturating_add(incoming_bytes) > bound {
        let (seal, start) = seal_entries(path, &entries, bound, now, incoming_bytes)?;
        keep_from = start;
        if seal.sealed_anything() {
            report = Some(seal);
        }
    }

    let mut full = String::with_capacity(
        existing.len() + lines.iter().map(String::len).sum::<usize>() + lines.len(),
    );
    for entry in &entries[keep_from..] {
        full.push_str(entry.line);
        full.push('\n');
    }
    for line in lines {
        full.push_str(line);
        full.push('\n');
    }
    let final_bytes = entries[keep_from..]
        .iter()
        .fold(incoming_bytes, |total, entry| {
            total.saturating_add(entry.bytes)
        });
    crate::edit_batch::write_atomic_prefixed(path, &full, "nask-archive")
        .map_err(ArchiveError::Io)?;
    sync_dir(dir)?;

    // The write is indivisible — one record, or one atomic batch — so the
    // file it lands in can exceed the bound. It also exceeds it when the
    // seal degraded at the ordinal ceiling and left whole chunks behind.
    // Either way nothing is split, nothing is truncated, and the report
    // names every record that shares the over-bound file.
    if bound > 0 && final_bytes > bound {
        // Say it out loud: the report is discarded by every production
        // seam, and a silent permanent violation is worse than the loud
        // refusal the degradation replaced.
        eprintln!(
            "{}",
            over_bound_warning(
                &crate::graph::vault_relative_path(vault, path),
                final_bytes,
                bound,
            )
        );
        let mut record_ids: Vec<String> = entries[keep_from..]
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        record_ids.extend(lines.iter().filter_map(|line| incoming_record_id(line)));
        let overflow = SegmentOverflow {
            path: path.to_path_buf(),
            bytes: final_bytes,
            bound,
            record_ids,
        };
        if let Some(report) = &mut report {
            report.overflow.push(overflow);
        } else {
            let mut fresh = SealReport::empty(path, &seal_period(path, now));
            fresh.overflow.push(overflow);
            report = Some(fresh);
        }
    }
    Ok(report)
}

/// Compact an issue into the closed archive: append its record and remove
/// its markdown file at `target` — the path the caller wrote (or resolved),
/// which is the file this compaction owns. The path is threaded in rather
/// than re-derived from `issue.slug`: the slug is path-derived state, and a
/// writer that settled the stem against the live file wrote a path the
/// carried slug does not name. Idempotent when the file is already gone (a
/// record that was archived twice is harmless — last line wins).
///
/// Under the per-archive-path flock the effective record for the id is
/// read first: a first close (no prior archived record) appends the
/// snapshot, and a re-compaction of an existing archived record emits
/// delta line(s) when the change lies in the delta vocabulary (a body
/// edit or a field outside it re-snapshots).
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors;
/// [`ArchiveError::InvalidRecord`] on a corrupt pre-existing line.
pub fn compact_on_close(vault: &Vault, issue: &Issue, target: &Path) -> Result<(), ArchiveError> {
    let path = closed_archive_path_for(vault, issue.project.as_deref());
    let _lock = crate::edit_batch::lock_archive_path(vault, &path)?;
    let before = read_archived_locked(vault, &path, &issue.id)?;
    let lines = emitted_record_lines(&path, before.as_ref(), issue)?;
    if !lines.is_empty() {
        append_line_impl_silent(vault, &path, &lines, chrono::Utc::now())?;
    }
    match fs::remove_file(target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Compact an issue into the closed archive with an UNDER-LOCK version
/// revalidation (the chain-B complete-RMW pattern): inside the
/// per-archive-path flock, the effective record for the id is re-read and
/// its version compared to the caller's token BEFORE the corrected record
/// is appended. A concurrent archive mutation that landed between the
/// caller's pre-write read and this append is a loud
/// [`ArchiveError::StaleVersion`], never a silent lost update. Used by
/// the archived (materialized) write tail — where the caller's token
/// bound to the archive fold — so a stale materialize/re-compact cannot
/// clobber a concurrent direct-JSON mutation. The re-compaction emits
/// delta line(s) when the change from the under-lock record lies in the
/// delta vocabulary, and re-snapshots otherwise.
///
/// `target` is the markdown the caller wrote and this compaction owns; it
/// is removed after the append, exactly as in [`compact_on_close`].
///
/// # Errors
///
/// [`ArchiveError::StaleVersion`] when the under-lock record has moved
/// past `expected`; [`ArchiveError::Io`] on filesystem errors;
/// [`ArchiveError::InvalidRecord`] on a corrupt pre-existing line.
pub(crate) fn compact_on_close_checked(
    vault: &Vault,
    issue: &Issue,
    expected: &str,
    target: &Path,
) -> Result<(), ArchiveError> {
    let path = closed_archive_path_for(vault, issue.project.as_deref());
    let _lock = crate::edit_batch::lock_archive_path(vault, &path)?;
    let before = read_archived_locked(vault, &path, &issue.id)?;
    if let Some(current) = &before {
        let actual = current.version();
        if actual != expected {
            return Err(ArchiveError::StaleVersion {
                target: issue.id.clone(),
                expected: expected.to_string(),
                actual,
            });
        }
    }
    let lines = emitted_record_lines(&path, before.as_ref(), issue)?;
    if !lines.is_empty() {
        append_line_impl_silent(vault, &path, &lines, chrono::Utc::now())?;
    }
    match fs::remove_file(target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The closed log path that carries the last record for `id`.
/// Delete resolution — the record being deleted must live in a CLOSED log
/// (a trashed record is terminal). Search order mirrors
/// [`read_closed_archived`], and a segment hit maps to that log's CURRENT
/// file: the flock is one key per logical log.
fn resolve_closed_path_for_id(vault: &Vault, id: &str) -> Result<PathBuf, ArchiveError> {
    for log in all_closed_logs(vault) {
        if last_record_in_log(&log, id)
            .map_err(ArchiveError::Issue)?
            .is_some()
        {
            return Ok(log.current);
        }
    }
    Err(ArchiveError::NotFound(id.to_string()))
}

/// Delete an ARCHIVED issue as a COMPLETE read-modify-write (the
/// the delete-archived same-class chain): hold the per-archive-path flock
/// of the closed log that carries the record, re-read the effective record
/// under that lock (freshest), revalidate the caller's token when one is
/// provided, and append it to the trash log — still under the closed lock
/// (nested trash flock; the closed→trash order has no inverse in the
/// codebase, so it is deadlock-free). A concurrent closed-log writer can
/// never interleave, so the trashed record is never stale and never
/// shadows a newer closed record (`read_archived` searches trash first).
///
/// # Errors
///
/// [`ArchiveError::NotFound`] when the id has no closed record;
/// [`ArchiveError::StaleVersion`] when `expected` does not match the
/// under-lock record; [`ArchiveError::Io`] on filesystem errors.
pub(crate) fn trash_archived(
    vault: &Vault,
    id: &str,
    expected: Option<&str>,
) -> Result<PathBuf, ArchiveError> {
    let closed = resolve_closed_path_for_id(vault, id)?;
    // Hold the closed-log flock across read → validate → trash append.
    let _closed_lock = crate::edit_batch::lock_archive_path(vault, &closed)?;
    let record = read_archived_locked(vault, &closed, id)?
        .ok_or_else(|| ArchiveError::NotFound(id.to_string()))?;
    if let Some(expected) = expected {
        let actual = record.version();
        if actual != expected {
            return Err(ArchiveError::StaleVersion {
                target: id.to_string(),
                expected: expected.to_string(),
                actual,
            });
        }
    }
    let trash = trash_archive_path_for(vault, record.project.as_deref());
    append_line_silent(vault, &trash, &[archive_line(&record)?], chrono::Utc::now())?;
    Ok(trash)
}

/// Compact an issue into the trash archive (delete). There is no file to
/// remove here — `delete_issue` handles the markdown side.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn compact_to_trash(vault: &Vault, issue: &Issue) -> Result<(), ArchiveError> {
    append_line_silent(
        vault,
        &trash_archive_path_for(vault, issue.project.as_deref()),
        &[archive_line(issue)?],
        chrono::Utc::now(),
    )
}

/// One operator archive run's outcome (`nask issue archive` /
/// `issue_archive`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct ArchiveClosedReport {
    /// Ids compacted into a closed archive (for a dry run: the ids that
    /// would be compacted), in run order.
    pub archived: Vec<String>,
    /// Named ids that had no live markdown file (the record is already in
    /// an archive log) — idempotent no-ops.
    pub already_archived: Vec<String>,
    /// Whether this run was a dry run (nothing was written).
    pub dry_run: bool,
}

/// Compact already-closed issue markdown files into the closed JSONL
/// archive — the operator-facing sibling of the close-time compaction
/// ([`compact_on_close`]).
///
/// Target selection:
/// - no `ids`: every live markdown issue whose status is `closed` (the
///   `--closed-only` scope), sorted by id;
/// - `ids` given: exactly those issues (id, file stem, or vault path —
///   the standard resolver). The whole request is classified up front: a
///   named issue that is NOT closed refuses the batch loudly
///   ([`ArchiveError::NotClosed`]) before anything is written, a named
///   trashed id refuses ([`ArchiveError::Trashed`]), and a named id with
///   no live file is reported in
///   [`ArchiveClosedReport::already_archived`].
///
/// A `dry_run` returns the plan without writing anything. A real run
/// compacts each issue under its per-issue flock (re-read + status
/// re-verify + append + file removal), so concurrent writers using the
/// same lock discipline cannot interleave a lost update; a status change
/// that lands between the up-front classification and the per-issue lock
/// is re-verified under the lock and refused there. Each compacted id's
/// record is verified resolvable after the append (the count invariant).
/// A re-run over an already-compacted set is a no-op.
///
/// # Errors
///
/// [`ArchiveError::NotClosed`] when a named issue is not closed;
/// [`ArchiveError::Trashed`] when a named id is trashed;
/// [`ArchiveError::Io`] / [`ArchiveError::Issue`] /
/// [`ArchiveError::InvalidRecord`] on filesystem or log failures;
/// [`ArchiveError::Verification`] when a compacted id has no record
/// after the append.
pub fn archive_closed_issues(
    vault: &Vault,
    ids: &[String],
    dry_run: bool,
) -> Result<ArchiveClosedReport, ArchiveError> {
    let mut report = ArchiveClosedReport {
        dry_run,
        ..ArchiveClosedReport::default()
    };
    if ids.is_empty() {
        let mut candidates: Vec<Issue> = crate::issue::list_issues(vault)?
            .into_iter()
            .filter(|issue| issue.status == IssueStatus::Closed)
            .collect();
        candidates.sort_by(|a, b| a.id.cmp(&b.id));
        for issue in &candidates {
            if dry_run {
                report.archived.push(issue.id.clone());
            } else {
                compact_closed_locked(vault, &issue.id, &mut report)?;
            }
        }
        return Ok(report);
    }
    // First pass: resolve + classify every named id up front, so an
    // open/trashed refusal rejects the whole request before any write.
    // `true` marks an id with no live markdown file (already archived).
    let mut planned: Vec<(String, bool)> = Vec::with_capacity(ids.len());
    for raw in ids {
        let resolved = crate::issue::read_issue(vault, raw)?;
        // `read_issue` falls back to the archive logs; only a resolvable
        // live path means the issue is a markdown file.
        match crate::issue::find_issue_path(vault, &resolved.id) {
            Ok(_) => {
                if resolved.status != IssueStatus::Closed {
                    return Err(ArchiveError::NotClosed {
                        id: resolved.id,
                        status: resolved.status.to_string(),
                    });
                }
                planned.push((resolved.id, false));
            }
            Err(crate::issue::IssueError::NotFound(_)) => {
                // No live file: a trashed record is terminal (refuse); a
                // closed record is an idempotent no-op.
                if read_trashed(vault, &resolved.id)?.is_some() {
                    return Err(ArchiveError::Trashed(resolved.id));
                }
                planned.push((resolved.id, true));
            }
            Err(error) => return Err(error.into()),
        }
    }
    // Second pass: list (dry run) or compact under each per-issue flock.
    for (id, already_archived) in planned {
        if already_archived {
            report.already_archived.push(id);
        } else if dry_run {
            report.archived.push(id);
        } else {
            compact_closed_locked(vault, &id, &mut report)?;
        }
    }
    Ok(report)
}

/// The per-issue locked compaction of one closed issue (the
/// [`archive_closed_issues`] core): under the per-issue flock the live
/// file is re-read and its status re-verified — a concurrent close,
/// reopen, or archive cannot interleave between the classification and
/// the append. The file the compaction removes is the path this read
/// resolved (never a carried-slug path). A file already gone is an
/// idempotent no-op.
fn compact_closed_locked(
    vault: &Vault,
    id: &str,
    report: &mut ArchiveClosedReport,
) -> Result<(), ArchiveError> {
    let _lock = crate::edit_batch::lock_issue(vault, id)?;
    match crate::issue::find_issue_path(vault, id) {
        Ok(path) => {
            let text = fs::read_to_string(&path)?;
            let issue =
                crate::issue::parse_issue(&crate::graph::vault_relative_path(vault, &path), &text)?;
            if issue.status != IssueStatus::Closed {
                return Err(ArchiveError::NotClosed {
                    id: issue.id,
                    status: issue.status.to_string(),
                });
            }
            compact_on_close(vault, &issue, &path)?;
            // Counts verified after: the appended record must resolve.
            let log = closed_archive_path_for(vault, issue.project.as_deref());
            if last_record_for(&log, &issue.id)?.is_none() {
                return Err(ArchiveError::Verification(issue.id));
            }
            report.archived.push(issue.id);
        }
        Err(crate::issue::IssueError::NotFound(_)) => {
            // A concurrent archive won the race: idempotent no-op.
            report.already_archived.push(id.to_string());
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Operator hydrate: materialize the effective fold from the parsed record.
// The source of truth is the RECORD, never the rendered markdown — a
// render→parse round trip drops the slug and reorders passthrough fields.
// The record stays untouched (the live file shadows it; markdown wins on
// read), so hydrate is a projection: no version token, no append.
// ---------------------------------------------------------------------------

/// Options for the operator hydrate verb (`vault archive hydrate`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HydrateOptions {
    /// Overwrite a live file (through the canonical writer, which sweeps
    /// stale copies) and bypass the `archive.hydrate_statuses` gate.
    pub force: bool,
    /// Skip ids whose live markdown file already exists — the bulk re-run
    /// no-op. Mutually exclusive with [`Self::force`].
    pub if_missing: bool,
}

/// One issue materialized by [`hydrate_issues`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HydratedIssue {
    /// The issue id.
    pub id: String,
    /// The markdown file written (for a dry run: the path that would be
    /// written).
    pub path: PathBuf,
    /// The record's stored status — hydrate never changes it.
    pub status: IssueStatus,
    /// The live file's read-back version token (its raw bytes, the token
    /// the unified read serves and the edit seam binds). Empty on a dry
    /// run (nothing was written to read back).
    pub version: String,
}

/// The plan/result of one operator hydrate run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HydrateReport {
    /// Ids materialized, in requested order (for a dry run: the ids that
    /// would materialize).
    pub hydrated: Vec<HydratedIssue>,
    /// Ids skipped because a live file already exists (`if_missing`).
    pub already_live: Vec<String>,
    /// Whether this was a dry run (nothing written).
    pub dry_run: bool,
}

/// Materialize the effective fold of each archived id to its canonical
/// markdown file — the operator hydrate verb.
///
/// The file lands at `issues/<stored-status>/<id>-<slug>.md` (under the
/// record's project when it has one) with `slug`, `comments`, `history`,
/// `linked_commits`, `subtasks`, and passthrough fields intact — the
/// record is parsed, never the rendered markdown (the unified-edit
/// hydration path's render→parse round trip drops the slug; this verb
/// must not). The record is left untouched and unmarked: the live file
/// shadows it and "markdown wins" on read.
///
/// The whole request is classified up front, so an unknown/trashed id, a
/// live-file collision, or a `archive.hydrate_statuses` denial refuses
/// the batch before any write:
/// - unknown id → [`ArchiveError::NotFound`];
/// - trashed id → [`ArchiveError::Trashed`] (restore is the reversal);
/// - live-file collision → [`ArchiveError::LiveFileExists`], unless
///   `if_missing` (skip, report in [`HydrateReport::already_live`]) or
///   `force` (overwrite through the canonical writer);
/// - status outside `archive.hydrate_statuses` →
///   [`ArchiveError::Hydration`], unless `force`.
///
/// Execution holds the per-issue flock across the collision re-check and
/// the markdown write (two hydrates of one id serialize), and the
/// effective record is re-read under the per-archive-path flock, so a
/// concurrent archive mutation cannot fold a stale record into the file.
/// A `dry_run` returns the plan (with the target paths) without writing;
/// its report rows carry an empty version token.
///
/// # Errors
///
/// [`ArchiveError::Usage`] for an empty id list or `force` with
/// `if_missing`; the refusal classes listed above;
/// [`ArchiveError::Io`] / [`ArchiveError::Issue`] on read/write failures.
pub fn hydrate_issues(
    vault: &Vault,
    ids: &[String],
    options: &HydrateOptions,
    dry_run: bool,
) -> Result<HydrateReport, ArchiveError> {
    if ids.is_empty() {
        return Err(ArchiveError::Usage(
            "hydrate requires at least one issue id".to_string(),
        ));
    }
    if options.force && options.if_missing {
        return Err(ArchiveError::Usage(
            "--force and --if-missing are mutually exclusive".to_string(),
        ));
    }
    let config = vault
        .archive_config()
        .map_err(|error| ArchiveError::Config(error.to_string()))?;
    let mut report = HydrateReport {
        dry_run,
        ..HydrateReport::default()
    };
    // Classify every id before any write. A trashed record is
    // terminal (it may also carry an older closed record — the record
    // class is the discriminator); no closed record is NotFound.
    let mut planned: Vec<Issue> = Vec::with_capacity(ids.len());
    let mut skipped: Vec<String> = Vec::new();
    for raw in ids {
        let id = raw.trim();
        if read_trashed(vault, id)?.is_some() {
            return Err(ArchiveError::Trashed(id.to_string()));
        }
        let Some(record) = read_closed_archived(vault, id)? else {
            return Err(ArchiveError::NotFound(id.to_string()));
        };
        if !options.force && !config.hydrate_statuses.contains(&record.status) {
            let allowed = config
                .hydrate_statuses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ArchiveError::Hydration(format!(
                "status {0} is not in archive.hydrate_statuses ([{allowed}])",
                record.status
            )));
        }
        match crate::issue::find_issue_path(vault, &record.id) {
            Ok(path) => {
                if options.if_missing {
                    skipped.push(record.id);
                    continue;
                }
                if !options.force {
                    return Err(ArchiveError::LiveFileExists {
                        id: record.id,
                        path: crate::graph::vault_relative_path(vault, &path),
                    });
                }
                planned.push(record);
            }
            Err(IssueError::NotFound(_)) => planned.push(record),
            Err(error) => return Err(error.into()),
        }
    }
    // Plan (dry run) or materialize under the locks, in request
    // order. A same-batch duplicate id would hydrate twice; the second
    // pass observes the live file from the first (or re-hydrates the
    // identical fold byte-for-byte).
    for record in planned {
        if dry_run {
            let path = crate::issue::issue_path_for(
                vault,
                record.project.as_deref(),
                record.status,
                &record.id,
                &record.slug,
            );
            report.hydrated.push(HydratedIssue {
                id: record.id,
                path,
                status: record.status,
                version: String::new(),
            });
        } else {
            report
                .hydrated
                .push(hydrate_one(vault, &record, options.force)?);
        }
    }
    report.already_live = skipped;
    Ok(report)
}

/// Materialize one archived record under its locks (the [`hydrate_issues`]
/// execution half): the per-issue flock spans the collision re-check and
/// the markdown write, and the record is re-read under the
/// per-archive-path flock so the fold is the one the archive holds for
/// the whole write (lock order: issue → archive, the restore order).
fn hydrate_one(vault: &Vault, planned: &Issue, force: bool) -> Result<HydratedIssue, ArchiveError> {
    let _issue_lock = crate::edit_batch::lock_issue(vault, &planned.id)?;
    // Re-resolve under the locks: a concurrent delete moves the record to
    // trash (refused), a concurrent run cannot change the fold while the
    // archive flock is held. `locked` keeps the archive flock alive
    // through the markdown write below.
    let mut locked = read_archived_for(vault, &planned.id)?;
    let Some(record) = locked.record.take() else {
        return Err(ArchiveError::NotFound(planned.id.clone()));
    };
    match crate::issue::find_issue_path(vault, &record.id) {
        Ok(path) if !force => {
            return Err(ArchiveError::LiveFileExists {
                id: record.id.clone(),
                path: crate::graph::vault_relative_path(vault, &path),
            });
        }
        Ok(_) | Err(IssueError::NotFound(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let path = crate::issue::materialize_issue_prechecked(vault, &record)?;
    let text = fs::read_to_string(&path)?;
    Ok(HydratedIssue {
        id: record.id,
        path,
        status: record.status,
        version: crate::edit_batch::version_for(&text),
    })
}

// ---------------------------------------------------------------------------
// Read-only operator surfaces: list / inspect / verify. These are
// report-only views over the same fold the read paths use — no append, no
// rewrite. `verify` is the one place that recomputes every stored
// `content_hash` (the hash-without-hash convention), catching silent
// corruption the parse-only doctor check cannot see.
// ---------------------------------------------------------------------------

/// The record generation of one archive line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveLineKind {
    /// A legacy v2 line — no `kind` key (parses as a snapshot).
    V2Snapshot,
    /// A v3 snapshot line (`"kind":"snapshot"`).
    Snapshot,
    /// A v3 delta line (`"kind":"delta"`).
    Delta,
}

/// Classify one non-empty archive line by its generation discriminator.
/// `None` is a `kind` value that is neither `snapshot` nor `delta`.
fn classify_line(text: &str) -> Option<ArchiveLineKind> {
    match record_kind_of(text) {
        Some(RecordKind::Delta) => Some(ArchiveLineKind::Delta),
        Some(RecordKind::Snapshot) => {
            if text.trim_start().starts_with(r#"{"kind":"#) {
                Some(ArchiveLineKind::Snapshot)
            } else {
                Some(ArchiveLineKind::V2Snapshot)
            }
        }
        None => None,
    }
}

/// Whether the line's stored `content_hash` matches the canonical form
/// the write-side convention hashes (the line without the marker key).
/// `None` when the line carries no tool-convention marker (a legacy v2
/// line, or a hand-written record whose marker is not the final key).
fn hash_check(line: &str) -> Option<bool> {
    let marker = ",\"content_hash\":\"";
    let idx = line.rfind(marker)?;
    let rest = &line[idx + marker.len()..];
    let end = rest.find('"')?;
    let stored = &rest[..end];
    let mut canonical = line[..idx].to_string();
    canonical.push('}');
    Some(content_hash(&canonical) == stored)
}

/// One archive line belonging to an inspected id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveRecordLine {
    /// The carrying log (display path).
    pub log: String,
    /// 1-based line number in the log.
    pub line: usize,
    /// The record generation.
    pub kind: ArchiveLineKind,
    /// Delta timestamp (None for snapshots).
    pub at: Option<String>,
    /// The [`DeltaAction`] wire name (`comment_add`, `comment_update`,
    /// `subtask_set`, `history_append`, `labels`, `priority`,
    /// `related_add`, `related_remove`, `supersedes_add`,
    /// `supersedes_remove`, `status_event`; None for snapshots).
    pub action: Option<String>,
    /// Whether the stored `content_hash` matches the reconstructed
    /// canonical line; `None` when the line carries no marker (v2).
    pub hash_ok: Option<bool>,
}

/// The read-only provenance report of one archived id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveInspectReport {
    /// The issue id.
    pub id: String,
    /// Every record line for the id, closed logs first then trash logs,
    /// in line order within each log (unparseable lines are skipped —
    /// doctor owns corruption reports).
    pub lines: Vec<ArchiveRecordLine>,
    /// The effective fold, in read order (trash first, then closed).
    pub effective: Issue,
    /// The effective record's canonical snapshot-line digest
    /// (`sha256:` of [`canonical_snapshot_line`]).
    pub digest: String,
    /// Whether a live markdown file exists for the id (the record is
    /// shadowed; markdown wins on read).
    pub shadowed: bool,
    /// The live markdown path when shadowed.
    pub live_path: Option<PathBuf>,
    /// The linked commits captured on the effective record.
    pub linked_commits: Vec<crate::git_links::LinkedCommit>,
}

/// Inspect one archived id: its record lines (with hash checks), the
/// effective fold, the effective digest, its shadow state, and the
/// linked-commit capture. `None` when no closed or trash record carries
/// the id.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn inspect_archived(
    vault: &Vault,
    id: &str,
) -> Result<Option<ArchiveInspectReport>, ArchiveError> {
    let Some(effective) = read_archived(vault, id).map_err(ArchiveError::Issue)? else {
        return Ok(None);
    };
    let mut lines = Vec::new();
    // Closed logs first, in fold order (segments ascending, then the
    // current file), then the trash logs — the log set, not one file.
    for log in all_closed_logs(vault) {
        let mut log_lines = stable_fold::<_, ArchiveError>(&log, |view| {
            let mut log_lines = Vec::new();
            walk_log_lines(view, |path, line_no, line| {
                push_inspect_line(&mut log_lines, path, line_no, line, id);
            })?;
            Ok(log_lines)
        })?;
        lines.append(&mut log_lines);
    }
    for path in all_trash_archive_paths(vault) {
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            push_inspect_line(&mut lines, &path, idx + 1, line, id);
        }
    }
    let live_path = crate::issue::find_issue_path(vault, &effective.id).ok();
    let digest = content_hash(&canonical_snapshot_line(&effective));
    Ok(Some(ArchiveInspectReport {
        id: effective.id.clone(),
        lines,
        digest,
        shadowed: live_path.is_some(),
        live_path,
        linked_commits: effective.linked_commits.clone().unwrap_or_default(),
        effective,
    }))
}

/// Append the `id`'s record line to `lines` when `line` carries it — the
/// per-line body [`inspect_archived`] shares between the closed log set
/// (walked in fold order) and the trash logs.
fn push_inspect_line(
    lines: &mut Vec<ArchiveRecordLine>,
    path: &Path,
    line_no: usize,
    line: &str,
    id: &str,
) {
    let Some(kind) = classify_line(line) else {
        return;
    };
    let display = path.display().to_string();
    match parse_archive_record(&display, line_no, line) {
        Ok(ParsedRecord::Snapshot(parsed)) if parsed.id == id => {
            lines.push(ArchiveRecordLine {
                log: display,
                line: line_no,
                kind,
                at: None,
                action: None,
                hash_ok: hash_check(line),
            });
        }
        Ok(ParsedRecord::Delta(delta)) if delta.id == id => {
            let action = match &delta.action {
                DeltaAction::CommentAdd { .. } => "comment_add",
                DeltaAction::CommentUpdate { .. } => "comment_update",
                DeltaAction::SubtaskSet { .. } => "subtask_set",
                DeltaAction::HistoryAppend { .. } => "history_append",
                DeltaAction::Labels { .. } => "labels",
                DeltaAction::Priority { .. } => "priority",
                DeltaAction::RelatedAdd { .. } => "related_add",
                DeltaAction::RelatedRemove { .. } => "related_remove",
                DeltaAction::SupersedesAdd { .. } => "supersedes_add",
                DeltaAction::SupersedesRemove { .. } => "supersedes_remove",
                DeltaAction::StatusEvent { .. } => "status_event",
            };
            lines.push(ArchiveRecordLine {
                log: display,
                line: line_no,
                kind,
                at: Some(delta.at),
                action: Some(action.to_string()),
                hash_ok: hash_check(line),
            });
        }
        _ => {}
    }
}

/// The log set an archive read covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArchiveScope {
    /// The closed logs only (the bounded archive).
    #[default]
    Closed,
    /// The trash logs only.
    Trash,
    /// Both the closed and the trash logs.
    All,
}

impl ArchiveScope {
    /// Whether the scope includes the closed logs.
    #[must_use]
    pub const fn includes_closed(self) -> bool {
        matches!(self, Self::Closed | Self::All)
    }

    /// Whether the scope includes the trash logs.
    #[must_use]
    pub const fn includes_trash(self) -> bool {
        matches!(self, Self::Trash | Self::All)
    }
}

/// One effective archived record row (`vault archive list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedRecordRow {
    /// The issue id.
    pub id: String,
    /// The record title.
    pub title: String,
    /// The record's stored status (never changed by hydration). A
    /// closed-log row arrives with the status the record held when it was
    /// archived: `closed` is a close, and any other stored status in a
    /// closed log is residue — archived under a status outside the current
    /// archive statuses; materialise it with `vault archive hydrate` and
    /// take it through a status transition to clear it. A trash-log row
    /// arrived by deletion and carries the status the issue held at
    /// deletion; recover it with `vault restore`.
    pub status: IssueStatus,
    /// The record's project, when it has one.
    pub project: Option<String>,
    /// The effective `updated_at` (the fold's).
    pub updated_at: String,
    /// The archive file carrying the id's LAST record line in total order
    /// (a segment or the current file; display path).
    pub log: String,
    /// Snapshot lines for the id across the WHOLE logical log (every
    /// segment plus the current file), including superseded ones (a chain
    /// is compacted away by `run`/`doctor fix`). Not a count within
    /// [`Self::log`], which names only the carrier of the last line.
    pub snapshots: usize,
    /// Delta lines for the id across the whole logical log, folded onto
    /// its last snapshot.
    pub deltas: usize,
    /// Whether a live markdown file exists for the id (shadowed record).
    pub shadowed: bool,
}

/// Selection for [`list_archive_records`]; every set filter is
/// conjunctive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveListFilter {
    /// The log set to read; defaults to the closed logs only.
    pub scope: ArchiveScope,
    /// Only this issue id.
    pub id: Option<String>,
    /// Only records whose stored status equals this value.
    pub status: Option<IssueStatus>,
    /// Only records carrying this project.
    pub project: Option<String>,
    /// Lower bound on the effective `updated_at` (RFC3339 or
    /// `YYYY-MM-DD`).
    pub since: Option<String>,
    /// Upper bound on the effective `updated_at` (RFC3339 or
    /// `YYYY-MM-DD`; a date includes the whole UTC day).
    pub until: Option<String>,
}

/// One id's fold state while walking a whole logical closed log: the
/// effective record, the record lines consumed, and the file that carried
/// the id's last line in total order.
struct FoldedRow {
    record: Issue,
    snapshots: usize,
    deltas: usize,
    carrier: String,
}

/// Fold one logical log into the per-id effective rows: the whole segment
/// set in total order, counting the record lines the fold consumed and
/// remembering the file that carried the id's LAST line. The accumulator
/// is rebuilt per attempt (the stable fold discards a disturbed one), so a
/// retry can never double-count.
fn fold_log_rows(
    log: &ClosedLog,
) -> Result<std::collections::BTreeMap<String, FoldedRow>, ArchiveError> {
    let mut fold: std::collections::BTreeMap<String, FoldedRow> = std::collections::BTreeMap::new();
    walk_log_lines(log, |path, line_no, line| {
        let display = path.display().to_string();
        let Ok(record) = parse_archive_record(&display, line_no, line) else {
            return;
        };
        match record {
            ParsedRecord::Snapshot(parsed) => {
                let id = parsed.id.clone();
                if let Some(entry) = fold.get_mut(&id) {
                    entry.record = *parsed;
                    entry.snapshots += 1;
                    entry.carrier.clone_from(&display);
                } else {
                    fold.insert(
                        id,
                        FoldedRow {
                            record: *parsed,
                            snapshots: 1,
                            deltas: 0,
                            carrier: display,
                        },
                    );
                }
            }
            ParsedRecord::Delta(delta) => {
                if let Some(entry) = fold.get_mut(&delta.id) {
                    let _ = delta.action.apply(&delta.at, &mut entry.record);
                    entry.deltas += 1;
                    entry.carrier.clone_from(&display);
                }
            }
        }
    })?;
    Ok(fold)
}

/// Push the filtered rows of one folded log onto `rows`.
fn push_archive_rows(
    rows: &mut Vec<ArchivedRecordRow>,
    live_stems: &std::collections::BTreeSet<String>,
    fold: std::collections::BTreeMap<String, FoldedRow>,
    filter: &ArchiveListFilter,
    since: Option<chrono::DateTime<chrono::Utc>>,
    until: Option<chrono::DateTime<chrono::Utc>>,
) {
    for (id, entry) in fold {
        let record = entry.record;
        if filter.id.as_deref().is_some_and(|wanted| wanted != id) {
            continue;
        }
        if filter.status.is_some_and(|status| record.status != status) {
            continue;
        }
        if filter
            .project
            .as_deref()
            .is_some_and(|project| record.project.as_deref() != Some(project))
        {
            continue;
        }
        if since.is_some_and(|bound| !at_or_after(&record.updated_at, bound)) {
            continue;
        }
        if until.is_some_and(|bound| !at_or_before(&record.updated_at, bound)) {
            continue;
        }
        rows.push(ArchivedRecordRow {
            shadowed: live_file_exists(live_stems, &id),
            id,
            title: record.title,
            status: record.status,
            project: record.project,
            updated_at: record.updated_at,
            log: entry.carrier,
            snapshots: entry.snapshots,
            deltas: entry.deltas,
        });
    }
}

/// List the effective records of the logs `filter.scope` selects (closed
/// logs by default, global and per-project), sorted by id. Reads are
/// lenient — unparseable lines are skipped (doctor/verify own corruption
/// reports) — and the fold is the same last-snapshot-plus-deltas walk the
/// read paths use, across the whole segment set.
///
/// An id present in more than one log appears once: the trash row wins — a
/// delete is the terminal record class the read, hydrate, and restore
/// paths treat as authoritative — and among closed logs the first in
/// discovery order wins (the stable sort keeps discovery order).
///
/// # Errors
///
/// [`ArchiveError::Usage`] when a `since`/`until` bound is neither
/// RFC3339 nor `YYYY-MM-DD`; [`ArchiveError::Io`] on filesystem errors.
pub fn list_archive_records(
    vault: &Vault,
    filter: &ArchiveListFilter,
) -> Result<Vec<ArchivedRecordRow>, ArchiveError> {
    let since = filter
        .since
        .as_deref()
        .map(|text| parse_window_bound(text, false))
        .transpose()?;
    let until = filter
        .until
        .as_deref()
        .map(|text| parse_window_bound(text, true))
        .transpose()?;
    let live_stems = live_issue_stems(vault)?;
    let mut rows: Vec<ArchivedRecordRow> = Vec::new();
    if filter.scope.includes_closed() {
        for log in all_closed_logs(vault) {
            let fold = stable_fold::<_, ArchiveError>(&log, fold_log_rows)?;
            push_archive_rows(&mut rows, &live_stems, fold, filter, since, until);
        }
    }
    if filter.scope.includes_trash() {
        for path in all_trash_archive_paths(vault) {
            let log = ClosedLog {
                current: path,
                segments: Vec::new(),
            };
            let fold = fold_log_rows(&log)?;
            push_archive_rows(&mut rows, &live_stems, fold, filter, since, until);
        }
    }
    rows.sort_by(|a, b| {
        let rank = |row: &ArchivedRecordRow| usize::from(!is_trash_log(Path::new(&row.log)));
        a.id.cmp(&b.id).then_with(|| rank(a).cmp(&rank(b)))
    });
    rows.dedup_by(|a, b| a.id == b.id);
    Ok(rows)
}

/// Parse a `since`/`until` bound: an RFC3339 timestamp or a
/// `YYYY-MM-DD` UTC date (with `end_of_day`, a date bound covers the
/// whole day — the inclusive `until` convention).
fn parse_window_bound(
    text: &str,
    end_of_day: bool,
) -> Result<chrono::DateTime<chrono::Utc>, ArchiveError> {
    use chrono::{NaiveDate, TimeZone as _, Utc};
    if let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(text) {
        return Ok(datetime.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let time = if end_of_day {
            date.and_hms_opt(23, 59, 59)
        } else {
            date.and_hms_opt(0, 0, 0)
        };
        if let Some(naive) = time {
            return Ok(Utc.from_utc_datetime(&naive));
        }
    }
    Err(ArchiveError::Usage(format!(
        "invalid time bound {text:?}: expected an RFC3339 timestamp or YYYY-MM-DD"
    )))
}

/// Whether `stamp` is at or after `bound`. An unparseable `stamp` is kept
/// (reads stay lenient; doctor owns corrupt timestamps).
fn at_or_after(stamp: &str, bound: chrono::DateTime<chrono::Utc>) -> bool {
    let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(stamp) else {
        return true;
    };
    datetime.with_timezone(&chrono::Utc) >= bound
}

/// Whether `stamp` is at or before `bound`. An unparseable `stamp` is
/// kept (the lenient-read policy).
fn at_or_before(stamp: &str, bound: chrono::DateTime<chrono::Utc>) -> bool {
    let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(stamp) else {
        return true;
    };
    datetime.with_timezone(&chrono::Utc) <= bound
}

/// The file stems of every live markdown issue (archive/trash excluded),
/// for shadow detection without a per-id directory walk.
fn live_issue_stems(vault: &Vault) -> Result<std::collections::BTreeSet<String>, ArchiveError> {
    let mut stems = std::collections::BTreeSet::new();
    for path in crate::index::markdown_files(vault, &vault.issues_dir())? {
        if let Some(stem) = path.file_stem().and_then(std::ffi::OsStr::to_str) {
            let _ = stems.insert(stem.to_string());
        }
    }
    Ok(stems)
}

/// Whether a live markdown file matches `id` by the canonical rule
/// (`<id>.md` or `<id>-<slug>.md`) — the same match [`crate::issue::find_issue_path`]
/// applies, resolved against a prebuilt stem set.
fn live_file_exists(stems: &std::collections::BTreeSet<String>, id: &str) -> bool {
    let prefix = format!("{id}-");
    stems
        .range(id.to_string()..)
        .next()
        .is_some_and(|stem| stem == id || stem.starts_with(&prefix))
}

/// Per-log statistics of one archive log (the `list --summary` and
/// `verify` stats block). The walk is lenient: unparseable lines are
/// counted in [`ArchiveLogStats::invalid`], never fatal.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveLogStats {
    /// The log path (display form).
    pub path: String,
    /// Non-empty record lines.
    pub lines: usize,
    /// The log's byte size.
    pub bytes: u64,
    /// Distinct ids with an effective record.
    pub ids: usize,
    /// Legacy v2 snapshot lines (no `kind` key).
    pub v2_snapshots: usize,
    /// v3 snapshot lines.
    pub snapshots: usize,
    /// Delta lines.
    pub deltas: usize,
    /// Lines that do not parse (invalid records and bad `kind` values).
    pub invalid: usize,
    /// Effective records shadowed by a live markdown file.
    pub shadowed: usize,
    /// `(deltas + superseded snapshots) / non-empty lines` — how much of
    /// the log is non-canonical.
    pub dirty_ratio: f64,
}

/// Statistics for the logs `scope` selects, in discovery order: one row
/// per archive file (a sealed segment, a current log, or a trash log).
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn archive_log_stats_in_scope(
    vault: &Vault,
    scope: ArchiveScope,
) -> Result<Vec<ArchiveLogStats>, ArchiveError> {
    let live_stems = live_issue_stems(vault)?;
    let mut stats = Vec::new();
    // One row per file, over a stable file set per logical log: a seal
    // committing mid-scan would otherwise let a segment appear (or the
    // current shrink) between the listing and the reads.
    if scope.includes_closed() {
        for log in all_closed_logs(vault) {
            let mut rows = stable_fold::<_, ArchiveError>(&log, |view| {
                let mut rows = Vec::new();
                for path in view.paths() {
                    if path.is_file() {
                        rows.push(log_stats_for(&path, &live_stems)?);
                    }
                }
                Ok(rows)
            })?;
            stats.append(&mut rows);
        }
    }
    if scope.includes_trash() {
        for path in all_trash_archive_paths(vault) {
            if path.is_file() {
                stats.push(log_stats_for(&path, &live_stems)?);
            }
        }
    }
    Ok(stats)
}

/// Statistics for every closed log (and, with `include_trash`, every
/// trash log), in discovery order.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn archive_log_stats(
    vault: &Vault,
    include_trash: bool,
) -> Result<Vec<ArchiveLogStats>, ArchiveError> {
    archive_log_stats_in_scope(
        vault,
        if include_trash {
            ArchiveScope::All
        } else {
            ArchiveScope::Closed
        },
    )
}

/// The lenient single-log stats walk behind [`archive_log_stats`] and
/// [`verify_archives`].
#[expect(
    clippy::cast_precision_loss,
    reason = "a ratio of line counts; usize counts never approach f64's 52-bit mantissa in practice (the dirty_ratio convention)"
)]
fn log_stats_for(
    path: &Path,
    live_stems: &std::collections::BTreeSet<String>,
) -> Result<ArchiveLogStats, ArchiveError> {
    let bytes = fs::metadata(path)?.len();
    let text = fs::read_to_string(path)?;
    let display = path.display().to_string();
    let mut lines = 0usize;
    let mut v2_snapshots = 0usize;
    let mut snapshots = 0usize;
    let mut deltas = 0usize;
    let mut invalid = 0usize;
    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut snapshot_lines: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        lines += 1;
        match classify_line(line) {
            Some(ArchiveLineKind::V2Snapshot | ArchiveLineKind::Snapshot) => {
                match parse_archive_record(&display, idx + 1, line) {
                    Ok(ParsedRecord::Snapshot(parsed)) => {
                        let _ = ids.insert(parsed.id.clone());
                        *snapshot_lines.entry(parsed.id).or_insert(0) += 1;
                        if classify_line(line) == Some(ArchiveLineKind::V2Snapshot) {
                            v2_snapshots += 1;
                        } else {
                            snapshots += 1;
                        }
                    }
                    _ => invalid += 1,
                }
            }
            Some(ArchiveLineKind::Delta) => match parse_archive_record(&display, idx + 1, line) {
                Ok(ParsedRecord::Delta(delta)) => {
                    let _ = ids.insert(delta.id);
                    deltas += 1;
                }
                _ => invalid += 1,
            },
            None => invalid += 1,
        }
    }
    let superseded: usize = snapshot_lines.values().map(|count| count - 1).sum();
    let dirty_ratio = if lines == 0 {
        0.0
    } else {
        (deltas + superseded) as f64 / lines as f64
    };
    let shadowed = ids
        .iter()
        .filter(|id| live_file_exists(live_stems, id))
        .count();
    Ok(ArchiveLogStats {
        path: display,
        lines,
        bytes,
        ids: ids.len(),
        v2_snapshots,
        snapshots,
        deltas,
        invalid,
        shadowed,
        dirty_ratio,
    })
}

/// The finding classes [`verify_archives`] reports (the corruption
/// classes; duplicate chains and cross-log overlaps are informational
/// fields, not findings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveVerifyFindingKind {
    /// The line does not parse as an issue or delta record.
    InvalidRecord,
    /// A `kind` value that is neither `snapshot` nor `delta`.
    BadKind,
    /// A delta before any snapshot for its id (cannot fold).
    OrphanDelta,
    /// The stored `content_hash` does not match the reconstructed
    /// canonical line — corruption the parse-only doctor check misses.
    HashMismatch,
}

/// One `verify` finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveVerifyFinding {
    /// The carrying log (display path).
    pub log: String,
    /// 1-based line number.
    pub line: usize,
    /// The finding class.
    pub kind: ArchiveVerifyFindingKind,
    /// The record id when the line parsed far enough to know one.
    pub id: Option<String>,
    /// Human-readable detail.
    pub detail: String,
}

/// The integrity report over the closed and trash logs.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveVerifyReport {
    /// Per-log statistics, in discovery order.
    pub logs: Vec<ArchiveLogStats>,
    /// Corruption-class findings, in log/line order.
    pub findings: Vec<ArchiveVerifyFinding>,
    /// Ids carrying more than one snapshot (superseded chains — normal
    /// between compactions; informational).
    pub duplicate_ids: Vec<String>,
    /// Ids present in both a closed log and a trash log (informational;
    /// a delete of an archived record leaves the closed chain in place).
    pub cross_log_ids: Vec<String>,
}

/// Verify archive integrity: parse every line, recompute every stored
/// `content_hash` (the hash-without-hash convention — the marker hashes
/// the canonical line without itself), classify record generations,
/// detect orphan deltas, duplicate chains, and cross-log id overlap, and
/// report per-log counts, sizes, and dirty ratios.
///
/// Scope: every closed and trash log by default, or one logical log when
/// a closed-log path is named — the current `closed.jsonl` or any sealed
/// segment; an absent current file is an empty group member, so the
/// canonical name always addresses its own log. A named path that no
/// discovery rule claims is a loud usage error, never read: the explicit
/// request cannot widen the read contract. Report-only — nothing is
/// rewritten; repair stays manual (doctor refuses corrupt logs loudly).
///
/// # Errors
///
/// [`ArchiveError::Usage`] when a named `log` does not exist, is not an
/// archive log, or is a file outside the discovery pattern
/// (`UnexpectedArchiveFile`); [`ArchiveError::Io`] on filesystem errors.
/// **Moment-in-time scan.** It takes one listing per group and reads it;
/// a seal committing during the scan can transiently show a duplicate row
/// or omit a segment, which a re-run clears. The record read paths
/// (`read`/`list`/`inspect`) fold through `stable_fold` and do not have
/// this window; verify's own cross-group accumulators (hash checks,
/// duplicate and cross-log id sets) are what keep it a single pass.
pub fn verify_archives(
    vault: &Vault,
    log: Option<&Path>,
) -> Result<ArchiveVerifyReport, ArchiveError> {
    // Verify groups, not bare files: the orphan-delta check is a TOTAL
    // order property, so a delta in one segment after a snapshot in an
    // earlier one is not an orphan. Each closed log is one group (its
    // segments ascending, then the current file); each trash log is its
    // own group (trash is never segmented).
    let mut groups: Vec<(Vec<PathBuf>, bool)> = Vec::new();
    if let Some(path) = log {
        if let Some(closed) = closed_log_containing(path) {
            // A named segment — or the logical current, present or
            // absent — verifies its whole logical log, in fold order.
            groups.push((closed.paths(), false));
        } else if is_trash_log(path) {
            // Trash is never segmented: one file, one group.
            if !path.is_file() {
                return Err(ArchiveError::Usage(format!(
                    "no such archive log: {}",
                    path.display()
                )));
            }
            groups.push((vec![path.to_path_buf()], true));
        } else if path.is_file() {
            // A file no discovery rule claims is never read as a log: an
            // explicit request cannot widen the read contract.
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            return Err(ArchiveError::Usage(if is_closed_log_name(name) {
                format!(
                    "unexpected archive file: {} is not read (UnexpectedArchiveFile); \
                     the closed log is {CLOSED_LOG_NAME} plus \
                     closed-<YYYY>-<MM>-<NNN>.jsonl segments",
                    path.display()
                )
            } else {
                format!("not an archive log: {}", path.display())
            }));
        } else {
            return Err(ArchiveError::Usage(format!(
                "no such archive log: {}",
                path.display()
            )));
        }
    } else {
        for closed in all_closed_logs(vault) {
            groups.push((closed.paths(), false));
        }
        for path in all_trash_archive_paths(vault) {
            groups.push((vec![path], true));
        }
    }
    let live_stems = live_issue_stems(vault)?;
    let mut report = ArchiveVerifyReport {
        logs: Vec::new(),
        findings: Vec::new(),
        duplicate_ids: Vec::new(),
        cross_log_ids: Vec::new(),
    };
    let mut closed_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut trash_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut snapshot_lines: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for (paths, is_trash) in groups {
        let mut seen_snapshot: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            report.logs.push(log_stats_for(&path, &live_stems)?);
            verify_log_lines(
                &path,
                is_trash,
                &mut seen_snapshot,
                &mut report,
                &mut closed_ids,
                &mut trash_ids,
                &mut snapshot_lines,
            )?;
        }
    }
    report.duplicate_ids = snapshot_lines
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(id, _)| id.clone())
        .collect();
    report.cross_log_ids = closed_ids.intersection(&trash_ids).cloned().collect();
    report.duplicate_ids.sort();
    Ok(report)
}

/// The per-line verify walk over one file of a group: parse every record,
/// recompute its stored hash, classify generations, and collect the id
/// sets the cross-log/duplicate reports need. `seen_snapshot` is the
/// GROUP's scope (one logical closed log — segments ascending, then the
/// current file), so the orphan-delta check follows the total order.
fn verify_log_lines(
    path: &Path,
    is_trash: bool,
    seen_snapshot: &mut std::collections::BTreeSet<String>,
    report: &mut ArchiveVerifyReport,
    closed_ids: &mut std::collections::BTreeSet<String>,
    trash_ids: &mut std::collections::BTreeSet<String>,
    snapshot_lines: &mut std::collections::HashMap<String, usize>,
) -> Result<(), ArchiveError> {
    let display = path.display().to_string();
    let text = fs::read_to_string(path)?;
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        let ids_for_log = if is_trash {
            &mut *trash_ids
        } else {
            &mut *closed_ids
        };
        match classify_line(line) {
            Some(ArchiveLineKind::V2Snapshot | ArchiveLineKind::Snapshot) => {
                match parse_archive_record(&display, line_no, line) {
                    Ok(ParsedRecord::Snapshot(parsed)) => {
                        let _ = ids_for_log.insert(parsed.id.clone());
                        *snapshot_lines.entry(parsed.id.clone()).or_insert(0) += 1;
                        let _ = seen_snapshot.insert(parsed.id.clone());
                        if hash_check(line) == Some(false) {
                            report.findings.push(ArchiveVerifyFinding {
                                log: display.clone(),
                                line: line_no,
                                kind: ArchiveVerifyFindingKind::HashMismatch,
                                id: Some(parsed.id),
                                detail: hash_mismatch_detail(line),
                            });
                        }
                    }
                    _ => report.findings.push(ArchiveVerifyFinding {
                        log: display.clone(),
                        line: line_no,
                        kind: ArchiveVerifyFindingKind::InvalidRecord,
                        id: None,
                        detail: "line does not parse as an issue record".to_string(),
                    }),
                }
            }
            Some(ArchiveLineKind::Delta) => match parse_archive_record(&display, line_no, line) {
                Ok(ParsedRecord::Delta(delta)) => {
                    let _ = ids_for_log.insert(delta.id.clone());
                    if !seen_snapshot.contains(&delta.id) {
                        report.findings.push(ArchiveVerifyFinding {
                            log: display.clone(),
                            line: line_no,
                            kind: ArchiveVerifyFindingKind::OrphanDelta,
                            id: Some(delta.id.clone()),
                            detail: format!(
                                "delta for {} appears before any snapshot for this id",
                                delta.id
                            ),
                        });
                    }
                    if hash_check(line) == Some(false) {
                        report.findings.push(ArchiveVerifyFinding {
                            log: display.clone(),
                            line: line_no,
                            kind: ArchiveVerifyFindingKind::HashMismatch,
                            id: Some(delta.id),
                            detail: hash_mismatch_detail(line),
                        });
                    }
                }
                _ => report.findings.push(ArchiveVerifyFinding {
                    log: display.clone(),
                    line: line_no,
                    kind: ArchiveVerifyFindingKind::InvalidRecord,
                    id: None,
                    detail: "line does not parse as a delta record".to_string(),
                }),
            },
            None => report.findings.push(ArchiveVerifyFinding {
                log: display.clone(),
                line: line_no,
                kind: ArchiveVerifyFindingKind::BadKind,
                id: None,
                detail: "the kind field must be \"snapshot\", \"delta\", or absent".to_string(),
            }),
        }
    }
    Ok(())
}

/// The `HashMismatch` detail: the stored marker against the recomputed
/// canonical hash.
fn hash_mismatch_detail(line: &str) -> String {
    let marker = ",\"content_hash\":\"";
    let stored = line
        .rfind(marker)
        .and_then(|idx| {
            let rest = &line[idx + marker.len()..];
            rest.find('"').map(|end| rest[..end].to_string())
        })
        .unwrap_or_default();
    format!("stored content_hash {stored:?} does not match the canonical line")
}

/// Doctor/lint findings across both archive files: every line must
/// parse as an issue record ([`ArchiveFindingKind::InvalidRecord`]).
/// Lines that parse are valid by construction — the record's
/// canonical-line hash marker is self-consistent by definition, so no
/// hash verification is performed.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn archive_findings(vault: &Vault) -> Result<Vec<ArchiveFinding>, ArchiveError> {
    let mut findings = Vec::new();
    // A name matching `closed*.jsonl` without being the current log or a
    // well-formed segment has no defined position in the fold, so it is
    // never read — a typo must fail loudly instead.
    for path in unexpected_closed_archive_files(vault) {
        findings.push(ArchiveFinding {
            path,
            line: 0,
            kind: ArchiveFindingKind::UnexpectedArchiveFile,
            id: None,
            detail: format!(
                "unexpected archive file: the closed log is {CLOSED_LOG_NAME} plus \
                 closed-<YYYY>-<MM>-<NNN>.jsonl segments; this file is not read"
            ),
        });
    }
    // The rotation bound, when the config resolves: a record that alone
    // exceeds it can never be brought under it, so it is flagged wherever
    // it sits. A config that does not load reports its own error
    // elsewhere; the structural walk must not double-fail on it.
    let bound = vault
        .archive_config()
        .ok()
        .map(|config| config.segment_max_bytes)
        .filter(|bound| *bound > 0);
    // Groups, not bare files: the orphan-delta check follows the TOTAL
    // order, so a delta in one segment after a snapshot in an earlier one
    // is not an orphan. Each closed log is scanned through the stable fold
    // (the per-attempt accumulator is rebuilt, so a retry cannot duplicate
    // a finding), and it carries the rotation bound; a trash log never
    // rotates.
    for log in all_closed_logs(vault) {
        let mut log_findings = stable_fold::<_, ArchiveError>(&log, |view| {
            let mut seen_snapshot: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut log_findings = Vec::new();
            for path in view.paths() {
                if !path.is_file() {
                    continue;
                }
                archive_findings_for_file(&path, &mut seen_snapshot, bound, &mut log_findings)?;
                push_over_bound_file_finding(&path, bound, &mut log_findings)?;
            }
            Ok(log_findings)
        })?;
        findings.append(&mut log_findings);
    }
    for path in all_trash_archive_paths(vault) {
        if !path.is_file() {
            continue;
        }
        let mut seen_snapshot: std::collections::HashSet<String> = std::collections::HashSet::new();
        archive_findings_for_file(&path, &mut seen_snapshot, None, &mut findings)?;
    }
    Ok(findings)
}

/// A closed-log FILE over the bound that holds more than one record.
///
/// A file holding exactly one record over the bound is the *indivisible*
/// case, and the per-record finding already names that record; a file
/// holding several is over the bound for a repairable reason — a lowered
/// bound, one atomic multi-record append, or a seal that degraded at the
/// month's ordinal ceiling — and no diagnostic may call that healthy. This
/// is the file-level half of [`ArchiveFindingKind::SegmentOverflow`]; a
/// repair seals it, which is what makes [`ArchiveFinding::is_repairable_bound_breach`]
/// the seal's predicate.
fn push_over_bound_file_finding(
    path: &Path,
    bound: Option<u64>,
    findings: &mut Vec<ArchiveFinding>,
) -> Result<(), ArchiveError> {
    let Some(bound) = bound else {
        return Ok(());
    };
    let bytes = fs::metadata(path)?.len();
    if bytes <= bound {
        return Ok(());
    }
    let text = fs::read_to_string(path)?;
    let records = text.lines().filter(|line| !line.trim().is_empty()).count();
    if records <= 1 {
        // One indivisible record: the record-level finding carries it.
        return Ok(());
    }
    findings.push(ArchiveFinding {
        path: path.to_path_buf(),
        line: 0,
        kind: ArchiveFindingKind::SegmentOverflow,
        id: None,
        detail: format!(
            "archive file is {bytes} bytes, over the {bound}-byte archive.segment.max_bytes bound and holding {records} records: sealing it needs a free ordinal (a seal degrades at the month's 999-segment ceiling) or a larger bound. Raise archive.segment.max_bytes (or set it to 0) to stop breaching the bound"
        ),
    });
    Ok(())
}

/// The per-file findings walk. `seen_snapshot` is the GROUP's scope (one
/// logical closed log, or one trash log).
fn archive_findings_for_file(
    path: &Path,
    seen_snapshot: &mut std::collections::HashSet<String>,
    bound: Option<u64>,
    findings: &mut Vec<ArchiveFinding>,
) -> Result<(), ArchiveError> {
    let text = fs::read_to_string(path)?;
    let display = path.display().to_string();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        // A single record over the rotation bound can never be brought
        // under it: the file holding it legitimately exceeds the bound,
        // and the report says which record is responsible.
        if let Some(bound) = bound
            && u64::try_from(line.len()).unwrap_or(u64::MAX) + 1 > bound
            && let Some(overflow_id) = incoming_record_id(line)
        {
            findings.push(ArchiveFinding {
                path: path.to_path_buf(),
                line: line_no,
                kind: ArchiveFindingKind::SegmentOverflow,
                id: Some(overflow_id),
                detail: format!(
                    "record is {bytes} bytes, over the {bound}-byte archive.segment.max_bytes bound: a JSONL record cannot be split, so it is kept whole and never truncated; any file holding it may exceed the bound. Raise archive.segment.max_bytes (or set it to 0) to hold this record under a bound",
                    bytes = u64::try_from(line.len()).unwrap_or(u64::MAX) + 1
                ),
            });
        }
        match record_kind_of(line) {
            Some(RecordKind::Snapshot) => match parse_archive_line(&display, line_no, line) {
                Ok(parsed) => {
                    let _ = seen_snapshot.insert(parsed.id);
                }
                Err(error) => findings.push(ArchiveFinding {
                    path: path.to_path_buf(),
                    line: line_no,
                    kind: ArchiveFindingKind::InvalidRecord,
                    id: None,
                    detail: error.to_string(),
                }),
            },
            Some(RecordKind::Delta) => match serde_json::from_str::<DeltaRecord>(line) {
                Ok(delta) => {
                    // A delta before any snapshot for its id cannot
                    // fold — loud finding.
                    if !seen_snapshot.contains(&delta.id) {
                        findings.push(ArchiveFinding {
                            path: path.to_path_buf(),
                            line: line_no,
                            kind: ArchiveFindingKind::OrphanDelta,
                            id: Some(delta.id.clone()),
                            detail: format!(
                                "delta for {} appears before any snapshot for this id",
                                delta.id
                            ),
                        });
                    }
                }
                Err(error) => findings.push(ArchiveFinding {
                    path: path.to_path_buf(),
                    line: line_no,
                    kind: ArchiveFindingKind::InvalidRecord,
                    id: None,
                    detail: format!("invalid delta record: {error}"),
                }),
            },
            None => findings.push(ArchiveFinding {
                path: path.to_path_buf(),
                line: line_no,
                kind: ArchiveFindingKind::BadKind,
                id: None,
                detail: "the kind field must be \"snapshot\", \"delta\", or absent".to_string(),
            }),
        }
    }
    Ok(())
}

/// One closed log's repair state — the shared predicate that plain
/// `doctor` evaluates and `doctor fix` acts on.
///
/// Both sides call [`archive_state`], so the report and the repair cannot
/// drift: whatever term a row names is the term the fix evaluates, and the
/// fix's post-run report is computed from the same function. The report
/// renders the terms that are conditions (findings, a ratio over the
/// threshold, an over-bound file, residue); [`Self::due`] additionally
/// carries the reclaim term, which is tidy-up rather than a finding.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedLogState {
    /// The logical log, in fold order.
    pub log: ClosedLog,
    /// The log's findings, in fold order. Every one of them is a
    /// maintenance signal; the file-level bound breach is the bound term's
    /// input rather than a structural finding, and every other finding is
    /// report-only.
    pub findings: Vec<ArchiveFinding>,
    /// The set-scoped dirty ratio (see [`dirty_ratio_in_log`]).
    pub dirty_ratio: f64,
    /// The ratio `archive.compact_dirty_ratio` asks for.
    pub threshold: f64,
    /// The lines a set-level chop would drop: snapshots superseded in a
    /// later file, pre-snapshot orphan deltas, and other fold-invisible
    /// lines. These are the lines a compaction reclaims, so their presence
    /// fires the trigger even when the ratio does not — a handful of
    /// superseded snapshots in a large canonical log scores far below any
    /// threshold.
    pub superseded_lines: usize,
    /// Files over the bound that hold more than one record — the bound
    /// term's repair candidates. A single indivisible record is the
    /// record-level finding instead, and cannot be repaired by any rewrite.
    pub over_bound: Vec<PathBuf>,
    /// Archived records whose stored status is not in
    /// `archive.archive_statuses`: historical residue from the retired cap
    /// (or a hand-edited log). Reported with `vault archive hydrate` as the
    /// recovery path; never repaired automatically.
    pub residue: Vec<(String, IssueStatus)>,
    /// Every effective record's id and stored status in this log, in id
    /// order — the same index walk that feeds [`Self::residue`], so the
    /// observability block reads the status buckets without a second pass
    /// over the log. A log whose strict index fails over an unparseable
    /// line is scanned leniently with the read fold's skip rule, so its
    /// valid records still reach the observability block.
    pub record_statuses: Vec<(String, IssueStatus)>,
    /// The rotation bound in force; `0` disables the bound term.
    pub bound: u64,
}

impl ClosedLogState {
    /// The structural term: the log carries a finding other than the
    /// file-level bound breach, whose repair the bound term owns. The two
    /// terms are independent: a file over the bound holding several records
    /// is a bound breach, not a structural finding.
    #[must_use]
    pub fn structural_due(&self) -> bool {
        self.findings
            .iter()
            .any(|finding| !finding.is_repairable_bound_breach())
    }

    /// The compaction term: the SET ratio exceeds the threshold.
    #[must_use]
    pub fn ratio_due(&self) -> bool {
        self.dirty_ratio > self.threshold
    }

    /// The reclaim term: the set-level chop would drop at least one line.
    #[must_use]
    pub const fn superseded_due(&self) -> bool {
        self.superseded_lines > 0
    }

    /// The bound term: a file is over `archive.segment.max_bytes`.
    #[must_use]
    pub const fn bound_due(&self) -> bool {
        !self.over_bound.is_empty()
    }

    /// The union `doctor` reports and `doctor fix` acts on: structural
    /// findings, a set ratio over the threshold, superseded lines, or a
    /// file over the bound. The four terms are independent — a file-level
    /// bound breach feeds the bound term, never the structural one. A clean
    /// canonical log under the bound matches none of them and is left
    /// byte-identical. Residue is deliberately outside the union — it is
    /// history to report, not a condition a repair may act on.
    #[must_use]
    pub fn due(&self) -> bool {
        self.structural_due() || self.ratio_due() || self.superseded_due() || self.bound_due()
    }
}

/// The repair state of the whole archive: one entry per closed log, plus
/// the stray `closed*.jsonl` names that belong to no log.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveState {
    /// One entry per closed log, in discovery order.
    pub logs: Vec<ClosedLogState>,
    /// Names matching `closed*.jsonl` that are neither the current log nor a
    /// well-formed segment: never read, report-only.
    pub stray: Vec<ArchiveFinding>,
}

/// Collect the archive's repair state: findings, set-scoped ratios,
/// superseded lines, over-bound files, and historical residue, per logical
/// log.
///
/// The O(total) walk the doctor already pays, done once for both the report
/// and the repair. Findings come from [`archive_findings`]; the ratio,
/// superseded count, and residue share one index walk.
///
/// A log that cannot be parsed is still REPORTABLE: its corrupt lines come
/// back as findings. The ratio and the superseded count read `0` there —
/// they need the strict index, and no ratio is defined over a line that
/// does not fold — while the record statuses and residue are scanned
/// leniently, skipping unparseable lines with the read fold's rule, so the
/// observability block still counts the valid records. The repair is where
/// corruption is loud: a compaction or a seal of that log fails with
/// [`ArchiveError::InvalidRecord`] and the doctor names the failure.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn archive_state(vault: &Vault, config: &ArchiveConfig) -> Result<ArchiveState, ArchiveError> {
    let findings = archive_findings(vault)?;
    let bound = config.segment_max_bytes;
    let threshold = doctor_compact_threshold(config);
    let mut logs: Vec<ClosedLogState> = Vec::new();
    let mut stray: Vec<ArchiveFinding> = Vec::new();
    for log in all_closed_logs(vault) {
        let paths = log.paths();
        let mut log_findings: Vec<ArchiveFinding> = Vec::new();
        let mut over_bound: Vec<PathBuf> = Vec::new();
        for path in &paths {
            // The file-level bound finding IS the over-bound predicate: it
            // fires on a file over the bound holding more than one record.
            if findings
                .iter()
                .any(|finding| finding.is_repairable_bound_breach() && &finding.path == path)
            {
                over_bound.push(path.clone());
            }
        }
        for finding in &findings {
            if paths.iter().any(|path| path == &finding.path) {
                log_findings.push(finding.clone());
            }
        }
        let index = LogIndex::walk(&log).ok();
        let dirty_ratio = dirty_ratio_in_log(&log).unwrap_or(0.0);
        let superseded_lines = index
            .as_ref()
            .map_or(0, |index| superseded_line_count(&log, index).unwrap_or(0));
        let mut record_statuses: Vec<(String, IssueStatus)> = match index.as_ref() {
            Some(index) => index
                .last_status
                .iter()
                .map(|(id, status)| (id.clone(), *status))
                .collect(),
            // A log that fails the strict index still has valid records:
            // fall back to the read fold's skip rule so one corrupt line
            // does not zero the observability block.
            None => LogIndex::statuses_skipping_corrupt_lines(&log)?,
        };
        record_statuses.sort_by(|left, right| left.0.cmp(&right.0));
        let residue: Vec<(String, IssueStatus)> = record_statuses
            .iter()
            .filter(|(_, status)| !config.archive_statuses.contains(status))
            .cloned()
            .collect();
        logs.push(ClosedLogState {
            log,
            findings: log_findings,
            dirty_ratio,
            threshold,
            superseded_lines,
            over_bound,
            residue,
            record_statuses,
            bound,
        });
    }
    for finding in findings {
        if !logs.iter().any(|state| state.log.contains(&finding.path)) {
            stray.push(finding);
        }
    }
    Ok(ArchiveState { logs, stray })
}

/// One sealed segment's size against the rotation bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentObservability {
    /// The segment file path.
    pub path: PathBuf,
    /// The segment's byte size.
    pub bytes: u64,
    /// Whether the segment exceeds the rotation bound.
    pub over_bound: bool,
}

/// One closed log's size and bound state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedLogObservability {
    /// The log's current append target (`closed.jsonl`).
    pub current: PathBuf,
    /// Bytes in the current file (`0` when absent).
    pub current_bytes: u64,
    /// Total bytes across the current file and its sealed segments.
    pub bytes: u64,
    /// Sealed segments, in fold order.
    pub segments: Vec<SegmentObservability>,
    /// Whether any file of the log exceeds the rotation bound.
    pub over_bound: bool,
    /// Records in this log whose stored status is outside
    /// `archive.archive_statuses`.
    pub residue: usize,
}

/// The archive's size-and-bound observability block: markdown issue
/// count, archived records by stored status, per-log and per-segment
/// sizes against the rotation bound, rotation state, seal count, and
/// residue — the shared shape behind `vault info` and `vault archive list
/// --summary`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveObservability {
    /// Markdown issue files under the issues tree (the live working set).
    pub markdown_issues: usize,
    /// Effective archived records across the closed logs.
    pub records: usize,
    /// Effective archived records by stored status, sorted by status.
    pub records_by_status: Vec<(IssueStatus, usize)>,
    /// The rotation bound in bytes (`archive.segment.max_bytes`); `0`
    /// disables rotation.
    pub bound_bytes: u64,
    /// Whether rotation is enabled (`bound_bytes > 0`).
    pub rotation_enabled: bool,
    /// Sealed segment files across every closed log.
    pub seal_count: usize,
    /// Archived records whose stored status is outside
    /// `archive.archive_statuses`.
    pub residue_count: usize,
    /// The stored statuses the residue records carry, sorted.
    pub residue_statuses: Vec<IssueStatus>,
    /// One row per closed log, in discovery order.
    pub logs: Vec<ClosedLogObservability>,
}

/// Measure the closed archive's size, bound, seals, and residue.
///
/// One walk surface for the observability block: the log set, bound,
/// residue, and stored-status buckets come from [`archive_state`] (the
/// predicate doctor reports and repairs from — one state walk, no second
/// archive pass), every byte count from the file itself, and the markdown
/// issue count from the caller (`vault_counts`, so the issues tree is
/// walked once). A seal is a file: the seal count is the number of
/// well-formed segment files across the closed logs, never a stored
/// counter.
///
/// `markdown_issues` is the live working-set count
/// ([`crate::vault::VaultCounts::issue_count`]) reported verbatim; `0` is
/// the empty-vault value.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors; [`ArchiveError::Issue`]
/// when the archive state cannot be collected.
pub fn archive_observability(
    vault: &Vault,
    config: &ArchiveConfig,
    markdown_issues: usize,
) -> Result<ArchiveObservability, ArchiveError> {
    let state = archive_state(vault, config)?;
    // The effective record set across the closed logs: the first log in
    // discovery order carries the record (matching the fold the read paths
    // apply); each log's record statuses already follow the read fold's
    // skip rule for unparseable lines, so one corrupt line does not zero
    // the set.
    let mut record_statuses: std::collections::BTreeMap<String, IssueStatus> =
        std::collections::BTreeMap::new();
    for log_state in &state.logs {
        for (id, status) in &log_state.record_statuses {
            let _ = record_statuses.entry(id.clone()).or_insert(*status);
        }
    }
    let mut status_counts: std::collections::BTreeMap<String, (IssueStatus, usize)> =
        std::collections::BTreeMap::new();
    for status in record_statuses.values() {
        let entry = status_counts
            .entry(status.to_string())
            .or_insert((*status, 0));
        entry.1 += 1;
    }
    let records_by_status: Vec<(IssueStatus, usize)> = status_counts.into_values().collect();
    let records = record_statuses.len();
    let bound = config.segment_max_bytes;
    let mut logs = Vec::with_capacity(state.logs.len());
    let mut seal_count = 0usize;
    let mut residue_count = 0usize;
    let mut residue_statuses: std::collections::BTreeMap<String, IssueStatus> =
        std::collections::BTreeMap::new();
    for log_state in &state.logs {
        let current = log_state.log.current().to_path_buf();
        let current_bytes = fs::metadata(&current).map_or(0, |meta| meta.len());
        let mut bytes = current_bytes;
        let mut over_bound = bound > 0 && current_bytes > bound;
        let mut segments = Vec::with_capacity(log_state.log.segments().len());
        for segment in log_state.log.segments() {
            let segment_bytes = fs::metadata(segment).map_or(0, |meta| meta.len());
            let segment_over_bound = bound > 0 && segment_bytes > bound;
            bytes = bytes.saturating_add(segment_bytes);
            over_bound = over_bound || segment_over_bound;
            segments.push(SegmentObservability {
                path: segment.clone(),
                bytes: segment_bytes,
                over_bound: segment_over_bound,
            });
        }
        seal_count += segments.len();
        residue_count += log_state.residue.len();
        for (_, status) in &log_state.residue {
            let _ = residue_statuses.insert(status.to_string(), *status);
        }
        logs.push(ClosedLogObservability {
            current,
            current_bytes,
            bytes,
            segments,
            over_bound,
            residue: log_state.residue.len(),
        });
    }
    Ok(ArchiveObservability {
        markdown_issues,
        records,
        records_by_status,
        bound_bytes: bound,
        rotation_enabled: bound > 0,
        seal_count,
        residue_count,
        residue_statuses: residue_statuses.into_values().collect(),
        logs,
    })
}

/// The result of one archive log compaction pass.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct CompactReport {
    /// The log path that was compacted.
    pub path: PathBuf,
    /// Record lines before compaction.
    pub before_lines: usize,
    /// Record lines after compaction (superseded lines dropped).
    pub after_lines: usize,
}

/// The archive dirty ratio of one **logical log** — the number the
/// doctor's trigger reads.
///
/// A per-file ratio cannot answer the question: a file holding only deltas
/// scores 1.000 and reads as a compaction emergency, while a snapshot-only
/// file scores 0.000 and never fires. The ratio is therefore computed over
/// the ordered set: `(deltas + snapshots that are not the last snapshot for
/// their id) / total lines`, where "last" means last in fold order across
/// every file of the log.
///
/// Memory is O(distinct ids), not O(lines): one index pass locates every
/// id's last snapshot, one counting pass adds up the totals. A missing file
/// reads as empty (a seal can race the discovery).
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when any line fails to parse (the ratio
/// of a corrupt log is undefined).
#[expect(
    clippy::cast_precision_loss,
    reason = "a ratio of line counts; usize counts never approach f64's 52-bit mantissa in practice"
)]
pub fn dirty_ratio_in_log(log: &ClosedLog) -> Result<f64, ArchiveError> {
    let index = LogIndex::walk(log)?;
    let mut total = 0usize;
    let mut dirty = 0usize;
    let mut global = 0usize;
    for path in log.paths() {
        let text = read_archive_text(&path)?;
        let display = path.display().to_string();
        for (position, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match parse_archive_record(&display, position + 1, line)? {
                ParsedRecord::Snapshot(parsed) => {
                    total += 1;
                    if index.last_snapshot.get(&parsed.id) != Some(&global) {
                        dirty += 1;
                    }
                }
                ParsedRecord::Delta(_) => {
                    total += 1;
                    dirty += 1;
                }
            }
            global += 1;
        }
    }
    if total == 0 {
        Ok(0.0)
    } else {
        Ok(dirty as f64 / total as f64)
    }
}

/// The dirty ratio the set-level chop of `log` would leave.
///
/// The chop retains exactly the fold's reachable lines, so the projected
/// ratio is the retained deltas over the retained lines: every retained
/// delta stays non-canonical by definition, and no retained snapshot is
/// superseded. A ratio the chop cannot bring under the threshold is
/// therefore a statement about deltas — appending a snapshot for an id is
/// what lowers it — not about lines a repair could reclaim.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when any line fails to parse (the ratio
/// of a corrupt log is undefined); [`ArchiveError::Io`] on filesystem
/// errors.
#[expect(
    clippy::cast_precision_loss,
    reason = "a ratio of line counts; usize counts never approach f64's 52-bit mantissa in practice"
)]
pub(crate) fn dirty_ratio_after_compaction_in_log(log: &ClosedLog) -> Result<f64, ArchiveError> {
    let index = LogIndex::walk(log)?;
    let mut total = 0usize;
    let mut dirty = 0usize;
    let mut offset = 0usize;
    for path in log.paths() {
        let text = read_archive_text(&path)?;
        let entries = compact_entries(&path, &text)?;
        for position in retained_indices(&entries, offset, &index) {
            total += 1;
            if !entries[position].is_snapshot {
                dirty += 1;
            }
        }
        offset = offset.saturating_add(entries.len());
    }
    if total == 0 {
        Ok(0.0)
    } else {
        Ok(dirty as f64 / total as f64)
    }
}

/// One parsed archive line, as compaction sees it: the fold-relevant id
/// and whether the line is a snapshot.
struct CompactEntry<'a> {
    /// The line text, without its newline.
    line: &'a str,
    /// Whether this line is a snapshot (rather than a delta).
    is_snapshot: bool,
    /// The id the line folds onto.
    id: String,
}

/// Parse `text` into compaction entries. Blank lines are skipped; a line
/// that does not parse rejects the chop loudly (a corrupt log is never
/// rewritten).
fn compact_entries<'a>(path: &Path, text: &'a str) -> Result<Vec<CompactEntry<'a>>, ArchiveError> {
    let display = path.display().to_string();
    let mut entries = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match parse_archive_record(&display, index + 1, line)? {
            ParsedRecord::Snapshot(parsed) => entries.push(CompactEntry {
                line,
                is_snapshot: true,
                id: parsed.id.clone(),
            }),
            ParsedRecord::Delta(delta) => entries.push(CompactEntry {
                line,
                is_snapshot: false,
                id: delta.id,
            }),
        }
    }
    Ok(entries)
}

/// The indices of `entries` a chop retains, given the log-wide maps of the
/// LAST snapshot's fold index per id and the snapshot count per id.
///
/// `offset` is the fold index of `entries[0]`; a single-file chop passes
/// `0` with maps built from that file's own entries, which reproduces the
/// per-file rule exactly. A set-level chop passes the log-wide maps, so a
/// snapshot superseded by a later file is dropped even though it is the
/// last one *in its file* — the fold skips it either way.
///
/// Retained: the last snapshot per id (in fold order); every delta after
/// that snapshot; and every delta whose id never had a snapshot anywhere
/// (an orphan chain, kept verbatim — no fold can reconstruct it).
fn retained_indices(entries: &[CompactEntry<'_>], offset: usize, index: &LogIndex) -> Vec<usize> {
    let mut retained = Vec::new();
    for (position, entry) in entries.iter().enumerate() {
        let global = offset.saturating_add(position);
        if entry.is_snapshot {
            if index.last_snapshot.get(&entry.id) == Some(&global) {
                retained.push(position);
            }
        } else {
            let after_last = index
                .last_snapshot
                .get(&entry.id)
                .is_some_and(|last| global > *last);
            if !index.last_snapshot.contains_key(&entry.id) || after_last {
                retained.push(position);
            }
        }
    }
    retained
}

/// Count the lines a set-level chop of `log` would drop — the reclaim term
/// of [`ClosedLogState::due`], computed from the index
/// [`archive_state`] already walked.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when a line does not parse;
/// [`ArchiveError::Io`] on filesystem errors.
fn superseded_line_count(log: &ClosedLog, index: &LogIndex) -> Result<usize, ArchiveError> {
    let mut dropped = 0usize;
    let mut offset = 0usize;
    for path in log.paths() {
        let text = read_archive_text(&path)?;
        let entries = compact_entries(&path, &text)?;
        dropped += entries.len() - retained_indices(&entries, offset, index).len();
        offset = offset.saturating_add(entries.len());
    }
    Ok(dropped)
}

/// Emit the pending-journal upserts one rewritten file's surviving ids
/// need: every id still present in the file upserts (the index re-reads
/// the effective record), and no id ever deletes — compaction removes no
/// effective record. The caller invokes this AFTER the rewrite has
/// persisted: a journal failure never fails the completed mutation, whose
/// net is the index fingerprint. All ops land in one coalesced
/// `pending.json` write.
fn journal_compaction(vault: &Vault, path: &Path, entries: &[CompactEntry<'_>], kept: &[usize]) {
    let kept_set: std::collections::HashSet<usize> = kept.iter().copied().collect();
    let mut surviving_ids: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        if kept_set.contains(&index) && seen.insert(entry.id.clone()) {
            surviving_ids.push(entry.id.clone());
        }
    }
    let vault_rel = path
        .strip_prefix(&vault.root)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string();
    let ops: Vec<(String, JournalOp)> = surviving_ids
        .iter()
        .map(|id| (format!("{vault_rel}#{id}"), JournalOp::Upsert))
        .collect();
    journal_record_many(vault, &ops);
}

/// What one file's chop would do.
struct ChopOutcome {
    /// Record lines before the chop.
    before: usize,
    /// Record lines after it.
    after: usize,
    /// The new text, or `None` when the chop changes nothing (no write, no
    /// journal op, no mtime churn).
    output: Option<String>,
    /// The retained line indices, for the journal's surviving-id set.
    kept: Vec<usize>,
}

/// Chop one file under the log-wide maps. Reads and parses one file at a
/// time, so memory stays O(largest file) rather than O(log set).
fn chop_file(
    path: &Path,
    text: &str,
    offset: usize,
    index: &LogIndex,
) -> Result<ChopOutcome, ArchiveError> {
    let entries = compact_entries(path, text)?;
    if entries.is_empty() {
        return Ok(ChopOutcome {
            before: 0,
            after: 0,
            output: None,
            kept: Vec::new(),
        });
    }
    let kept = retained_indices(&entries, offset, index);
    let before = entries.len();
    if kept.len() == before {
        return Ok(ChopOutcome {
            before,
            after: before,
            output: None,
            kept,
        });
    }
    let mut output = String::with_capacity(text.len());
    for &index in &kept {
        output.push_str(entries[index].line);
        output.push('\n');
    }
    if output == text {
        return Ok(ChopOutcome {
            before,
            after: before,
            output: None,
            kept,
        });
    }
    Ok(ChopOutcome {
        before,
        after: kept.len(),
        output: Some(output),
        kept,
    })
}

/// The fold facts one logical log yields in a single streaming pass:
/// every id's LAST snapshot index in fold order, and the status that
/// snapshot stores. Memory is O(distinct ids), never O(lines).
struct LogIndex {
    /// Id -> the fold index of its last snapshot.
    last_snapshot: std::collections::HashMap<String, usize>,
    /// Id -> the status its last snapshot stores.
    last_status: std::collections::HashMap<String, IssueStatus>,
}

impl LogIndex {
    /// Walk `log`'s ordered files once, collecting both maps.
    ///
    /// Strict: any unparseable line fails the walk, which the repair paths
    /// rely on to reject a corrupt log loudly. The observability status
    /// scan falls back to [`Self::statuses_skipping_corrupt_lines`].
    fn walk(log: &ClosedLog) -> Result<Self, ArchiveError> {
        let mut index = Self {
            last_snapshot: std::collections::HashMap::new(),
            last_status: std::collections::HashMap::new(),
        };
        let mut global = 0usize;
        for path in log.paths() {
            let text = read_archive_text(&path)?;
            let display = path.display().to_string();
            for (position, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                if let ParsedRecord::Snapshot(parsed) =
                    parse_archive_record(&display, position + 1, line)?
                {
                    index.last_status.insert(parsed.id.clone(), parsed.status);
                    index.last_snapshot.insert(parsed.id.clone(), global);
                }
                global += 1;
            }
        }
        Ok(index)
    }

    /// Walk `log` leniently for the stored status of every valid snapshot
    /// record: unparseable lines are skipped with the same rule the read
    /// fold applies (doctor flags them), so one corrupt line does not zero
    /// a log that still folds. Output is sorted by id.
    fn statuses_skipping_corrupt_lines(
        log: &ClosedLog,
    ) -> Result<Vec<(String, IssueStatus)>, ArchiveError> {
        let mut statuses: std::collections::BTreeMap<String, IssueStatus> =
            std::collections::BTreeMap::new();
        for path in log.paths() {
            let text = read_archive_text(&path)?;
            let display = path.display().to_string();
            for (position, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(ParsedRecord::Snapshot(parsed)) =
                    parse_archive_record(&display, position + 1, line)
                {
                    let _ = statuses.insert(parsed.id.clone(), parsed.status);
                }
            }
        }
        Ok(statuses.into_iter().collect())
    }
}

/// Read one log file, treating a missing file as empty (a segment-only log
/// has no current file yet, and a discovery can race a seal).
fn read_archive_text(path: &Path) -> Result<String, ArchiveError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

/// One planned file rewrite of a set-level chop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPlan {
    /// The file the chop would rewrite.
    pub path: PathBuf,
    /// Record lines before the chop.
    pub before_lines: usize,
    /// Record lines after it.
    pub after_lines: usize,
}

/// The set-level chop of one log, planned without writing: the file
/// rewrites the run would make and the current file's post-chop text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionProjection {
    /// One entry per file the run would rewrite, in fold order. Files the
    /// chop leaves unchanged are absent — they are not rewritten at all, so
    /// their mtime never moves.
    pub plans: Vec<CompactionPlan>,
    /// The text the current file holds after the chop; `None` when the
    /// chop leaves it byte-identical.
    pub current: Option<String>,
}

/// Plan the set-level chop of `log` and project the current file's
/// post-chop text, WITHOUT writing.
///
/// A repair compacts first and seals the post-compaction current, so a
/// seal plan computed from the file as it stands can name a layout the run
/// never creates. The projection is the content the seal will actually
/// pack.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when any line does not parse (a corrupt
/// log rejects the chop loudly); [`ArchiveError::Io`] on filesystem errors.
pub fn project_compaction_in_log(
    vault: &Vault,
    log: &ClosedLog,
) -> Result<CompactionProjection, ArchiveError> {
    project_compaction_in_log_inner(log).map_err(|error| project_invalid_record(vault, error))
}

/// [`project_compaction_in_log`] without the vault-path error projection.
fn project_compaction_in_log_inner(log: &ClosedLog) -> Result<CompactionProjection, ArchiveError> {
    let index = LogIndex::walk(log)?;
    let current = log.current();
    let mut plans = Vec::new();
    let mut projected = None;
    let mut offset = 0usize;
    for path in log.paths() {
        let text = read_archive_text(&path)?;
        let outcome = chop_file(&path, &text, offset, &index)?;
        offset = offset.saturating_add(outcome.before);
        let Some(output) = outcome.output else {
            continue;
        };
        if path == current {
            projected = Some(output);
        }
        plans.push(CompactionPlan {
            path,
            before_lines: outcome.before,
            after_lines: outcome.after,
        });
    }
    Ok(CompactionProjection {
        plans,
        current: projected,
    })
}

/// Compact a whole logical log: keep the last snapshot per id **in fold
/// order**, every delta after it, and every orphan chain, dropping the
/// lines the fold already skips.
///
/// The chop is set-scoped: a snapshot superseded by a record in a LATER
/// file is dropped even though it is the last one in its own file, because
/// the fold skips it either way. The chop is fold-preserving — the fold
/// takes the last snapshot in total order — and never evicts a record.
///
/// **Only files whose lines actually change are rewritten.** A sealed
/// segment is never appended to, never re-chunked, and never opened for
/// writing when its own retained set is unchanged: the chop writes a file
/// only when a line inside it becomes unreachable in the fold. A file whose
/// every line is superseded is left EMPTY rather than deleted — its path
/// stays in the fold (an empty file contributes nothing) and history keeps
/// the bytes.
///
/// The chop does not fsync the directory: a lost compaction is harmless
/// (re-running it converges), unlike a lost seal, which is why the seal
/// pays for that durability and this does not.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when any line does not parse;
/// [`ArchiveError::Io`] on filesystem errors.
pub fn compact_closed_log(
    vault: &Vault,
    log: &ClosedLog,
) -> Result<Vec<CompactReport>, ArchiveError> {
    compact_closed_log_inner(vault, log).map_err(|error| project_invalid_record(vault, error))
}

/// [`compact_closed_log`] without the vault-path error projection.
fn compact_closed_log_inner(
    vault: &Vault,
    log: &ClosedLog,
) -> Result<Vec<CompactReport>, ArchiveError> {
    let _lock = crate::edit_batch::lock_archive_path(vault, log.current())?;
    // Re-discover under the lock: the caller's view may predate a seal.
    let log = closed_log_for(log.current());
    let index = LogIndex::walk(&log)?;
    let mut reports = Vec::new();
    let mut offset = 0usize;
    for path in log.paths() {
        let text = read_archive_text(&path)?;
        let outcome = chop_file(&path, &text, offset, &index)?;
        offset = offset.saturating_add(outcome.before);
        let Some(output) = outcome.output else {
            continue;
        };
        crate::edit_batch::write_atomic_prefixed(&path, &output, "nask-archive")?;
        let entries = compact_entries(&path, &text)?;
        journal_compaction(vault, &path, &entries, &outcome.kept);
        reports.push(CompactReport {
            path,
            before_lines: outcome.before,
            after_lines: outcome.after,
        });
    }
    Ok(reports)
}

/// One pending-journal index op: the payload value
/// under `entries` in `.nask/index/pending.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalOp {
    /// The index entry is current — re-read the effective record.
    Upsert,
    /// The index entry does not exist — remove it. The persisted format
    /// keeps both tokens, but no archive operation produces this one: no
    /// archive path deletes a record.
    Delete,
}

impl JournalOp {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

/// The archive-side pending-journal emitter: records one
/// archive-line index op — keyed by the vault-relative archive path plus
/// `#<id>` (e.g. `issues/.archive/closed.jsonl#<id>`) — into
/// `.nask/index/pending.json` in the exact documented shape
/// `{"entries": {"<path>": "upsert" | "delete"}}`, coalescing by map
/// overwrite (last-wins). It MUST run AFTER the archive mutation has
/// persisted: **a journal failure NEVER fails the
/// completed mutation** — every error is swallowed and a missed entry only
/// trips the index fingerprint on the next query (full-rebuild fallback,
/// never wrong results). The general `journal_record`
/// (the full pending-journal slice) supersedes this producer when it
/// lands; the on-disk shape here is byte-identical so the two slot
/// together. The
/// journal targets the same per-path flock machinery as every archive
/// writer (`edit_batch::lock_target_path`) — a distinct path from the
/// archive log, so acquiring it inside the archive-path critical section
/// introduces no self-re-entry and the lock order is the
/// single archive-path → journal-path direction.
pub fn journal_record(vault: &Vault, key: &str, op: JournalOp) {
    journal_record_many(vault, &[(key.to_string(), op)]);
}

/// The batched journal emitter underlying [`journal_record`]: applies
/// `ops` to `.nask/index/pending.json` in ONE flock-spanning read-merge-
/// write (never one rewrite per op — compaction of a many-record log must
/// stay within the perf envelope). The whole batch is best-effort: a
/// journal failure NEVER fails any already-completed mutation.
fn journal_record_many(vault: &Vault, ops: &[(String, JournalOp)]) {
    if ops.is_empty() {
        return;
    }
    let result = (|| -> std::io::Result<()> {
        let journal_path = vault.root.join(".nask").join("index").join("pending.json");
        let _journal_lock = crate::edit_batch::lock_target_path(vault, &journal_path)?;
        let mut entries: serde_json::Map<String, serde_json::Value> =
            fs::read_to_string(&journal_path)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|value| {
                    value
                        .get("entries")
                        .and_then(serde_json::Value::as_object)
                        .cloned()
                })
                .unwrap_or_default();
        for (key, op) in ops {
            entries.insert(key.clone(), serde_json::json!(op.as_str()));
        }
        let payload = serde_json::json!({ "entries": entries }).to_string();
        if let Some(parent) = journal_path.parent() {
            fs::create_dir_all(parent)?;
        }
        crate::edit_batch::write_atomic_prefixed(&journal_path, &payload, "nask-archive-journal")?;
        Ok(())
    })();
    let _ = result;
}

#[cfg(test)]
mod rotation_read_stability {
    #![expect(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "unit tests exercise failure paths and unwrap freely"
    )]

    use super::*;

    /// A torn listing is a *gap*, not a duplicate superset: a reader that
    /// lists the log set before a seal and reads the current file after it
    /// sees the new remainder without the records the seal moved out. The
    /// fold must detect that the set moved and run again.
    #[test]
    fn a_fold_over_a_pre_seal_listing_still_sees_every_record() {
        let dir =
            crate::test_support::scratch_path(format!("nask-archive-torn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let vault = Vault::init(&dir, "NASK").unwrap();
        let archive = vault.issues_dir().join(".archive");
        fs::create_dir_all(&archive).unwrap();

        let template = crate::issue::create_issue(&vault, "Torn template", Some("body")).unwrap();
        let line = |n: usize| {
            let mut issue = template.clone();
            issue.id = format!("NASK-{n:06}");
            format!("{}\n", archive_line(&issue).unwrap())
        };

        // The pre-seal state: one segment holding records 0..6, the current
        // holding 6..12.
        fs::write(
            archive.join("closed-2026-11-001.jsonl"),
            (0..6).map(line).collect::<String>(),
        )
        .unwrap();
        fs::write(
            archive.join("closed.jsonl"),
            (6..12).map(line).collect::<String>(),
        )
        .unwrap();
        // The reader's listing, taken BEFORE the seal commits.
        let stale = closed_log_in(&archive)
            .0
            .expect("the pre-seal log is discovered");
        assert_eq!(stale.segments().len(), 1, "one segment before the seal");

        // A seal commits: records 6..12 rename into a new segment, and the
        // current is rewritten to a remainder holding one new record.
        fs::write(
            archive.join("closed-2026-11-002.jsonl"),
            (6..12).map(line).collect::<String>(),
        )
        .unwrap();
        fs::write(archive.join("closed.jsonl"), line(12)).unwrap();

        // Folding through the STALE listing must still see all thirteen.
        let effective = effective_records_in_log(&stale).unwrap();
        let ids: Vec<&str> = effective.iter().map(|issue| issue.id.as_str()).collect();
        assert_eq!(ids.len(), 13, "the gap would show as 7 records: {ids:?}");
        for n in 6..12 {
            let id = format!("NASK-{n:06}");
            assert!(
                ids.contains(&id.as_str()),
                "{id} lives in the segment the stale listing never saw: {ids:?}"
            );
        }
        // The same guard covers a mutation's resolve step.
        assert!(
            last_record_in_log(&stale, "NASK-000009").unwrap().is_some(),
            "a record in the unseen segment still resolves"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The durability helper is a plain fsync: it works on a directory and
    /// tolerates one that is gone.
    #[cfg(unix)]
    #[test]
    fn sync_dir_tolerates_a_missing_directory() {
        let dir =
            crate::test_support::scratch_path(format!("nask-archive-sync-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        sync_dir(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        sync_dir(&dir).unwrap();
    }

    /// Off Unix `sync_dir` is a documented no-op by deliberate trade, not
    /// by platform impossibility: Windows reaches the primitive through
    /// `OpenOptionsExt::custom_flags` + `sync_all` (see `sync_dir`'s doc).
    /// What must not happen is treating a refused directory open as an
    /// append failure — that broke every archive write on the shipped
    /// Windows targets. This test only compiles and runs on a non-Unix
    /// host; the Unix job asserts the same contract by construction (that
    /// arm is `Ok(())` with no filesystem access).
    #[cfg(not(unix))]
    #[test]
    fn sync_dir_is_a_documented_no_op_off_unix() {
        sync_dir(Path::new("/definitely/not/a/real/archive/directory")).unwrap();
        sync_dir(&std::env::temp_dir()).unwrap();
    }

    /// The fold's attempt budget is a refusal, not a mixed view: when the
    /// log set moves in every attempt, the read errors instead of returning
    /// a result stitched from incompatible attempts.
    #[test]
    fn a_fold_that_never_holds_still_is_refused() {
        let dir = crate::test_support::scratch_path(format!(
            "nask-archive-unstable-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let vault = Vault::init(&dir, "NASK").unwrap();
        let archive = vault.issues_dir().join(".archive");
        fs::create_dir_all(&archive).unwrap();
        let template = crate::issue::create_issue(&vault, "Unstable", Some("body")).unwrap();
        let line = |n: usize| {
            let mut issue = template.clone();
            issue.id = format!("NASK-{n:06}");
            format!("{}\n", archive_line(&issue).unwrap())
        };
        fs::write(archive.join("closed.jsonl"), line(0)).unwrap();
        fs::write(archive.join("closed-2026-11-001.jsonl"), line(1)).unwrap();
        let log = closed_log_in(&archive).0.expect("the log is discovered");

        let mut ordinal = 2usize;
        let error = stable_fold::<(), IssueError>(&log, |view| {
            // Every attempt commits a new segment, so the set never holds
            // still for the whole read window.
            fs::write(
                archive.join(format!("closed-2026-11-{ordinal:03}.jsonl")),
                line(ordinal),
            )
            .unwrap();
            ordinal += 1;
            let mut lines = 0usize;
            walk_log_lines(view, |_, _, _| lines += 1)?;
            Ok(())
        })
        .expect_err("a fold that never holds still must be refused");
        let message = error.to_string();
        assert!(
            message.contains("changed under 3 consecutive fold attempts"),
            "the refusal says why: {message}"
        );
        assert!(message.contains("possibly-mixed"), "{message}");
        assert_eq!(
            ordinal, 5,
            "three attempts ran, each committing one segment"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The over-bound warning is one clean operator-facing line: both the
    /// numbers, the remedy, and none of the folded-literal whitespace a
    /// multi-line source string can leave behind.
    #[test]
    fn the_over_bound_warning_is_one_clean_line() {
        let message = over_bound_warning("issues/.archive/closed.jsonl", 5463, 4096);
        assert!(!message.contains("  "), "{message:?}");
        assert!(!message.contains('\n'), "{message:?}");
        assert!(message.contains("5463"), "{message}");
        assert!(message.contains("4096"), "{message}");
        assert!(message.contains("archive.segment.max_bytes"), "{message}");
        assert!(message.contains("set it to 0"), "{message}");
    }
}
