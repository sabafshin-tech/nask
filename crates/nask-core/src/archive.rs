// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! JSONL append-archive for compacted issues (closed/trash/hard-cap
//! eviction).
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
//!   git-native) written by close,
//!   re-open-re-close, body edits (re-snapshot), hard-cap eviction,
//!   and trash. Legacy v2 lines WITHOUT the key deserialize as snapshots —
//!   zero migration.
//! - **delta** `D` — a small post-close mutation ([`DeltaRecord`] /
//!   [`DeltaAction`]: `comment_add`, `subtask_set`, `history_append`)
//!   folded onto the last snapshot of the same id in line order
//!   ([`read_archived`] and friends). A delta before any snapshot is an
//!   orphan — skipped by reads, flagged by doctor
//!   ([`ArchiveFindingKind::OrphanDelta`]).
//!
//! Every record carries a `content_hash` key appended by [`archive_line`]
//! / [`delta_line`]: the sha256 of the canonical line (the same JSON
//! without the marker — hash-without-hash). The marker is
//! write-side-only: no read path verifies it. The record's `status`
//! field is authoritative: `closed.jsonl` also receives hard-cap-evicted
//! records whose status is not protected.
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
//! - Hard cap: after a status-based compaction, when the markdown issue
//!   count exceeds `archive.hard_limit` (default 1000), the oldest
//!   issues (by `updated_at`, oldest first) compact until the count is
//!   at or under the limit. Statuses in `archive.protected_statuses`
//!   (default: the active machine's set — see
//!   [`ArchiveConfig::for_machine`]) are never evicted.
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

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::issue::{ALL_STATUSES, Issue, IssueError, IssueStatus, issue_path_for};
use crate::vault::Vault;
use crate::workflow::StatusMachine;

/// Default hard cap on markdown issue files: when the count exceeds this
/// after a close, the oldest non-protected issues compact.
pub const DEFAULT_HARD_LIMIT: usize = 1000;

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
/// statuses compact on write, which are protected from hard-cap eviction,
/// which may hydrate to markdown on edit — is config data, not code.
///
/// `PartialEq` only (not `Eq`): `compact_dirty_ratio` is a float.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::module_name_repetitions)]
pub struct ArchiveConfig {
    /// Storage format for the append logs (`jsonl`).
    pub format: ArchiveFormat,
    /// Statuses that compact on write (default: `[closed]`).
    pub archive_statuses: Vec<IssueStatus>,
    /// Statuses the hard-cap eviction may never touch (default: the
    /// working set — open, `in_progress`, review, `needs_changes`, fix,
    /// `re_review`, integrate).
    pub protected_statuses: Vec<IssueStatus>,
    /// Statuses that may materialize to a markdown file on edit
    /// (default: every status).
    pub hydrate_statuses: Vec<IssueStatus>,
    /// Hard cap on markdown issue files; eviction is a safety valve that
    /// runs after a status-based compaction.
    pub hard_limit: usize,
    /// The auto dirty-ratio compaction trigger (the Kafka
    /// `min.cleanable.dirty.ratio` analogue). `None` = auto compaction OFF
    /// — manual + doctor-hygiene are the only triggers until a measured
    /// archive exceeds ~50k lines.
    pub compact_dirty_ratio: Option<f64>,
    /// Retention on the CLOSED log only. Unset fields = unbounded
    /// (the v1 default).
    pub retention: ArchiveRetention,
}

/// Retention tiers (`archive.retention`), applied to the closed log
/// only (the trash archive stays ephemeral). Both fields default to
/// unbounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArchiveRetention {
    /// Maximum retained lines on the closed log — the oldest effective
    /// ids (by first-seen order) are evicted until the count is at or
    /// under the cap. `None` = unbounded.
    pub max_lines: Option<usize>,
    /// Maximum age of a retained closed record in days (by effective
    /// `updated_at`). `None` = unbounded.
    pub max_age_days: Option<u64>,
}

impl Default for ArchiveConfig {
    /// The default policy, mirroring the built-in behavior:
    /// closed compacts, the working set is protected, every status
    /// hydrates, hard cap 1000.
    fn default() -> Self {
        Self {
            format: ArchiveFormat::Jsonl,
            archive_statuses: vec![IssueStatus::Closed],
            protected_statuses: vec![
                IssueStatus::Open,
                IssueStatus::InProgress,
                IssueStatus::Review,
                IssueStatus::NeedsChanges,
                IssueStatus::Fix,
                IssueStatus::ReReview,
                IssueStatus::Integrate,
            ],
            hydrate_statuses: ALL_STATUSES.to_vec(),
            hard_limit: DEFAULT_HARD_LIMIT,
            compact_dirty_ratio: None,
            retention: ArchiveRetention::default(),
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
    /// - `protected_statuses`: the machine's ACTIVE set — `sequence ∪
    ///   custom` minus `closed` under an enforcing machine. A free-form
    ///   machine (`status_fsm: false`) has no configured sets but can
    ///   hold every status, so every non-closed status is protected.
    ///   The full FSM derives exactly the static list
    ///   (`open`, `in_progress`, `review`, `needs_changes`, `fix`,
    ///   `re_review`, `integrate`);
    ///   the simple machine derives `open`, `in_progress`, `blocked`,
    ///   `deferred`.
    /// - `hydrate_statuses`: the machine's reachable set
    ///   ([`StatusMachine::reachable_statuses`]: `sequence ∪ custom ∪
    ///   {blocked, deferred, closed}`) — an evicted record must be able
    ///   to materialize for any status the machine can hold.
    /// - `hard_limit` 1000; auto dirty-ratio compaction off;
    ///   retention unbounded.
    #[must_use]
    pub fn for_machine(machine: &StatusMachine) -> Self {
        let non_closed = || {
            ALL_STATUSES
                .iter()
                .copied()
                .filter(|status| *status != IssueStatus::Closed)
        };
        let protected_statuses: Vec<IssueStatus> = if machine.fsm {
            non_closed()
                .filter(|status| {
                    machine.sequence.contains(status) || machine.custom.contains(status)
                })
                .collect()
        } else {
            non_closed().collect()
        };
        Self {
            format: ArchiveFormat::Jsonl,
            archive_statuses: vec![IssueStatus::Closed],
            protected_statuses,
            hydrate_statuses: machine.reachable_statuses(),
            hard_limit: DEFAULT_HARD_LIMIT,
            compact_dirty_ratio: None,
            retention: ArchiveRetention::default(),
        }
    }

    /// Parse the `archive:` key of a nask.yaml document. A missing key
    /// yields the machine-derived defaults ([`Self::for_machine`]): a
    /// simple vault protects open/`in_progress`/blocked/deferred, the
    /// explicit FSM reproduces the static lists exactly. A
    /// config whose status machine does not resolve (malformed
    /// `status_*` keys) falls back to the static compiled block — the
    /// machine's own parse error surfaces on the status surface, and
    /// archive load must not newly fail. Unknown keys and malformed
    /// values error loudly (the config strictness convention); explicit
    /// keys win over the derived defaults byte-for-byte.
    ///
    /// # Errors
    ///
    /// [`ArchiveError::Config`] when the `archive:` value is not a
    /// mapping, carries an unknown key, an unknown status, or a value is
    /// malformed.
    #[expect(
        clippy::too_many_lines,
        reason = "one readable strict parser for every archive config key (statuses, hard limit, dirty ratio, retention)"
    )]
    pub fn load_from_config(yaml: &str) -> Result<Self, ArchiveError> {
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
                "archive_statuses" | "protected_statuses" | "hydrate_statuses" => {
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
                        "protected_statuses" => config.protected_statuses = statuses,
                        _ => config.hydrate_statuses = statuses,
                    }
                }
                "hard_limit" => {
                    let raw = value.as_u64().ok_or_else(|| {
                        ArchiveError::Config(
                            "archive.hard_limit must be a positive integer".to_string(),
                        )
                    })?;
                    let limit = usize::try_from(raw).map_err(|_| {
                        ArchiveError::Config("archive.hard_limit is out of range".to_string())
                    })?;
                    if limit == 0 {
                        return Err(ArchiveError::Config(
                            "archive.hard_limit must be >= 1".to_string(),
                        ));
                    }
                    config.hard_limit = limit;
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
                "retention" => {
                    let retention_map = value.as_mapping().ok_or_else(|| {
                        ArchiveError::Config("archive.retention must be a mapping".to_string())
                    })?;
                    for (ret_key_value, ret_value) in retention_map {
                        let ret_key = ret_key_value.as_str().ok_or_else(|| {
                            ArchiveError::Config(
                                "archive.retention keys must be strings".to_string(),
                            )
                        })?;
                        match ret_key {
                            "max_lines" => {
                                let raw = ret_value.as_u64().ok_or_else(|| {
                                    ArchiveError::Config(
                                        "archive.retention.max_lines must be a positive integer"
                                            .to_string(),
                                    )
                                })?;
                                let max_lines = usize::try_from(raw).map_err(|_| {
                                    ArchiveError::Config(
                                        "archive.retention.max_lines is out of range".to_string(),
                                    )
                                })?;
                                if max_lines == 0 {
                                    return Err(ArchiveError::Config(
                                        "archive.retention.max_lines must be >= 1".to_string(),
                                    ));
                                }
                                config.retention.max_lines = Some(max_lines);
                            }
                            "max_age_days" => {
                                let raw = ret_value.as_u64().ok_or_else(|| {
                                    ArchiveError::Config(
                                        "archive.retention.max_age_days must be a positive integer"
                                            .to_string(),
                                    )
                                })?;
                                if raw == 0 {
                                    return Err(ArchiveError::Config(
                                        "archive.retention.max_age_days must be >= 1".to_string(),
                                    ));
                                }
                                config.retention.max_age_days = Some(raw);
                            }
                            other => {
                                return Err(ArchiveError::Config(format!(
                                    "unknown key {other:?} in archive.retention (expected max_lines, max_age_days)"
                                )));
                            }
                        }
                    }
                }
                other => {
                    return Err(ArchiveError::Config(format!(
                        "unknown key {other:?} in archive (expected format, archive_statuses, protected_statuses, hydrate_statuses, hard_limit, compact_dirty_ratio, retention)"
                    )));
                }
            }
        }
        Ok(config)
    }
}

/// The default doctor-hygiene dirty-ratio threshold:
/// `0.5`, the Kafka `min.cleanable.dirty.ratio` default — the design's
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
        /// Archive file path (for error messages).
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
         archived (use `delete` for live issues)"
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
         (`restore` / the restore tool), then write against the live file"
    )]
    Trashed(String),
    /// The operator hydrate verb refused: a live markdown file already
    /// exists for the id (the restore clobber-guard class). The overwrite
    /// is explicit (`force`), the skip is explicit (`if_missing`).
    #[error(
        "refusing to hydrate {id}: a live file exists at {path} \
         (use `force` to overwrite, or `if_missing` to skip)"
    )]
    LiveFileExists {
        /// The issue id.
        id: String,
        /// The live markdown path the collision was observed at.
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
}

impl DeltaAction {
    /// Replay this delta onto `issue` (in place) with the record's `at`.
    /// Each arm reproduces the exact mutation the corresponding
    /// direct-JSON mutator performs, so a fold is byte-identical to the
    /// original sequential mutations (returns the effective record shape
    /// the pre-delta read paths returned).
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
        }
        Ok(())
    }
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

/// The append log for status-compacted and hard-cap-evicted issues.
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
/// order. Timestamps are never an ordering input (they are retention-age
/// and `list --since/--until` inputs only).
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
/// retention/compaction target the closed logs only).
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
            message: "the `kind` field must be \"snapshot\", \"delta\", or absent".to_string(),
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
    remove_trash_record_unlocked(path, id)
}

/// The flock-free per-log rewrite of [`remove_trash_record_in`]: the
/// caller already holds the per-trash-log flock (or uses it under the
/// single critical section of [`remove_trash_record_checked`]).
fn remove_trash_record_unlocked(path: &Path, id: &str) -> Result<(), ArchiveError> {
    let text = fs::read_to_string(path)?;
    let mut kept: Vec<String> = Vec::new();
    let mut changed = false;
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let record = parse_archive_record(&path.display().to_string(), idx + 1, line)?;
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
            remove_trash_record_unlocked(&path, &expected.id)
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
/// first, then closed — the same order as [`read_archived`]) with a
/// fresh canonical-line hash computed over its own canonical line.
/// Returns the log path the record was written to.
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
/// path, whose `lock_target` is the same path-keyed lock): resolve and
/// append without a nested (deadlocking) acquire.
pub(crate) fn write_archived_locked(vault: &Vault, issue: &Issue) -> Result<PathBuf, ArchiveError> {
    // Re-resolve inside the lock: the effective log may have changed
    // since a pre-lock resolution by the caller.
    let path = resolve_log_for(vault, issue)?;
    // Never append a mutation into a trash log — deletion is
    // terminal; `restore` (which prunes the record) is the reversal.
    if is_trash_log(&path) {
        return Err(ArchiveError::Trashed(issue.id.clone()));
    }
    append_line_impl(&path, &[archive_line(issue)?])?;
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
    append_line_impl(&locked.path, &[line])?;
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
    append_line_impl(&locked.path, &[line])?;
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
    append_line_impl(&locked.path, &[line])?;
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
    append_line_impl(&locked.path, &[line])?;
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
        if line.trim().is_empty() {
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

/// The effective record for `id` in `log`: the last snapshot for the id in
/// total order with every delta after it applied. This is the log-set form
/// of [`last_record_for`] — "last line wins" generalises to
/// **last-line-in-total-order-wins**. Orphan deltas and unparseable lines
/// are skipped (doctor flags them); a later snapshot resets the chain.
fn last_record_in_log(log: &ClosedLog, id: &str) -> Result<Option<Issue>, IssueError> {
    let mut state: Option<Issue> = None;
    walk_log_lines(log, |path, line_no, line| {
        if let Ok(record) = parse_archive_record(&path.display().to_string(), line_no, line) {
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
    })?;
    Ok(state)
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
    let mut records: std::collections::BTreeMap<String, Issue> = std::collections::BTreeMap::new();
    walk_log_lines(log, |path, line_no, line| {
        if let Ok(record) = parse_archive_record(&path.display().to_string(), line_no, line) {
            match record {
                ParsedRecord::Snapshot(parsed) => {
                    // Last-line-in-total-order-wins for snapshots: `insert`
                    // returns the superseded record, deliberately dropped.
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
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors;
/// [`ArchiveError::InvalidRecord`] when a pre-existing line does not
/// parse as an issue record.
fn append_line(vault: &Vault, path: &Path, lines: &[String]) -> Result<(), ArchiveError> {
    let _lock = crate::edit_batch::lock_archive_path(vault, path)?;
    append_line_impl(path, lines)
}

/// The shared fallback entry point for the concurrency tests:
/// the validated read-validate-rewrite core, with the caller already
/// holding the per-archive-path flock. Not a public-domain API — the
/// serialized gateway is
/// [`crate::edit_batch::append_archive_line`], which acquires the lock.
pub(crate) fn append_archive_line_impl(path: &Path, lines: &[String]) -> Result<(), ArchiveError> {
    append_line_impl(path, lines)
}

/// The validated read-validate-rewrite core. The caller holds the
/// per-archive-path flock; no lock is acquired here so
/// [`write_archived`] can keep its resolve-and-append under ONE
/// critical section without a nested (deadlocking) acquire.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors;
/// [`ArchiveError::InvalidRecord`] when a pre-existing line does not
/// parse as an issue record.
fn append_line_impl(path: &Path, lines: &[String]) -> Result<(), ArchiveError> {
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
    let mut full = String::with_capacity(
        existing.len() + lines.iter().map(String::len).sum::<usize>() + lines.len(),
    );
    for (idx, line) in existing.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        parse_archive_record(&path.display().to_string(), idx + 1, line)?;
        full.push_str(line);
        full.push('\n');
    }
    for line in lines {
        full.push_str(line);
        full.push('\n');
    }
    crate::edit_batch::write_atomic_prefixed(path, &full, "nask-archive").map_err(ArchiveError::Io)
}

/// Compact an issue into the closed archive: append its record and remove
/// its markdown file. Idempotent when the file is already gone (a record
/// that was archived twice is harmless — last line wins).
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn compact_on_close(vault: &Vault, issue: &Issue) -> Result<(), ArchiveError> {
    append_line(
        vault,
        &closed_archive_path_for(vault, issue.project.as_deref()),
        &[archive_line(issue)?],
    )?;
    let target = issue_path_for(
        vault,
        issue.project.as_deref(),
        issue.status,
        &issue.id,
        &issue.slug,
    );
    match fs::remove_file(&target) {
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
/// clobber a concurrent direct-JSON mutation.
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
) -> Result<(), ArchiveError> {
    let path = closed_archive_path_for(vault, issue.project.as_deref());
    let _lock = crate::edit_batch::lock_archive_path(vault, &path)?;
    if let Some(current) = last_record_for(&path, &issue.id)? {
        let actual = current.version();
        if actual != expected {
            return Err(ArchiveError::StaleVersion {
                target: issue.id.clone(),
                expected: expected.to_string(),
                actual,
            });
        }
    }
    append_line_impl(&path, &[archive_line(issue)?])?;
    let target = issue_path_for(
        vault,
        issue.project.as_deref(),
        issue.status,
        &issue.id,
        &issue.slug,
    );
    match fs::remove_file(&target) {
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
    append_line(vault, &trash, &[archive_line(&record)?])?;
    Ok(trash)
}

/// Compact an issue into the trash archive (delete). There is no file to
/// remove here — `delete_issue` handles the markdown side.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn compact_to_trash(vault: &Vault, issue: &Issue) -> Result<(), ArchiveError> {
    append_line(
        vault,
        &trash_archive_path_for(vault, issue.project.as_deref()),
        &[archive_line(issue)?],
    )
}

/// The hard-cap safety valve: when the markdown issue count exceeds
/// `config.hard_limit`, compact the oldest non-protected issues (by
/// `updated_at`, oldest first; ties break on id) until the count is at or
/// under the limit. Statuses in `config.protected_statuses` are never
/// evicted. Returns the ids of the issues compacted.
///
/// # Errors
///
/// [`ArchiveError::Io`] on filesystem errors.
pub fn enforce_hard_limit(
    vault: &Vault,
    config: &ArchiveConfig,
) -> Result<Vec<String>, ArchiveError> {
    let count = crate::index::markdown_files(&vault.issues_dir())?.len();
    if count <= config.hard_limit {
        return Ok(Vec::new());
    }
    let mut issues = crate::issue::list_issues(vault)?;
    issues.sort_by(|a, b| {
        (a.updated_at.as_str(), a.id.as_str()).cmp(&(b.updated_at.as_str(), b.id.as_str()))
    });
    let mut compacted = Vec::new();
    for issue in &issues {
        if count - compacted.len() <= config.hard_limit {
            break;
        }
        if config.protected_statuses.contains(&issue.status) {
            continue;
        }
        compact_on_close(vault, issue)?;
        compacted.push(issue.id.clone());
    }
    Ok(compacted)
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
/// the append. A file already gone is an idempotent no-op.
fn compact_closed_locked(
    vault: &Vault,
    id: &str,
    report: &mut ArchiveClosedReport,
) -> Result<(), ArchiveError> {
    let _lock = crate::edit_batch::lock_issue(vault, id)?;
    match crate::issue::find_issue_path(vault, id) {
        Ok(path) => {
            let text = fs::read_to_string(&path)?;
            let issue = crate::issue::parse_issue(&path.display().to_string(), &text)?;
            if issue.status != IssueStatus::Closed {
                return Err(ArchiveError::NotClosed {
                    id: issue.id,
                    status: issue.status.to_string(),
                });
            }
            compact_on_close(vault, &issue)?;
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
                        path: path.display().to_string(),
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
                path: path.display().to_string(),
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
    /// Delta action name (`comment_add`, `subtask_set`, `history_append`;
    /// None for snapshots).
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
        walk_log_lines(&log, |path, line_no, line| {
            push_inspect_line(&mut lines, path, line_no, line, id);
        })
        .map_err(ArchiveError::Issue)?;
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

/// One effective archived record row (`vault archive list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedRecordRow {
    /// The issue id.
    pub id: String,
    /// The record title.
    pub title: String,
    /// The record's stored status (never changed by hydration).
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

/// List the effective records of every closed log (global and
/// per-project), sorted by id. Reads are lenient — unparseable lines are
/// skipped (doctor/verify own corruption reports) — and the fold is the
/// same last-snapshot-plus-deltas walk the read paths use, across the
/// whole segment set.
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
    for log in all_closed_logs(vault) {
        // Fold across the whole log set while counting the record lines the
        // fold consumed and remembering the file that carried the id's
        // LAST line in total order.
        let mut fold: std::collections::BTreeMap<String, FoldedRow> =
            std::collections::BTreeMap::new();
        walk_log_lines(&log, |path, line_no, line| {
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
        })
        .map_err(ArchiveError::Issue)?;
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
                shadowed: live_file_exists(&live_stems, &id),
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
    rows.sort_by(|a, b| a.id.cmp(&b.id));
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
    for path in crate::index::markdown_files(&vault.issues_dir())? {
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
    let mut paths = all_closed_archive_paths(vault);
    if include_trash {
        paths.extend(all_trash_archive_paths(vault));
    }
    let live_stems = live_issue_stems(vault)?;
    let mut stats = Vec::new();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        stats.push(log_stats_for(&path, &live_stems)?);
    }
    Ok(stats)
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
                     the closed log is `{CLOSED_LOG_NAME}` plus \
                     `closed-<YYYY>-<MM>-<NNN>.jsonl` segments",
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
                            detail: "delta appears before any snapshot for this id".to_string(),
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
                detail: "the `kind` field must be \"snapshot\", \"delta\", or absent".to_string(),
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
                "unexpected archive file: the closed log is `{CLOSED_LOG_NAME}` plus \
                 `closed-<YYYY>-<MM>-<NNN>.jsonl` segments; this file is not read"
            ),
        });
    }
    // Groups, not bare files: the orphan-delta check follows the TOTAL
    // order, so a delta in one segment after a snapshot in an earlier one
    // is not an orphan.
    let mut groups: Vec<Vec<PathBuf>> = all_closed_logs(vault)
        .into_iter()
        .map(|log| log.paths())
        .collect();
    for path in all_trash_archive_paths(vault) {
        groups.push(vec![path]);
    }
    for paths in groups {
        let mut seen_snapshot: std::collections::HashSet<String> = std::collections::HashSet::new();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            archive_findings_for_file(&path, &mut seen_snapshot, &mut findings)?;
        }
    }
    Ok(findings)
}

/// The per-file findings walk. `seen_snapshot` is the GROUP's scope (one
/// logical closed log, or one trash log).
fn archive_findings_for_file(
    path: &Path,
    seen_snapshot: &mut std::collections::HashSet<String>,
    findings: &mut Vec<ArchiveFinding>,
) -> Result<(), ArchiveError> {
    let text = fs::read_to_string(path)?;
    let display = path.display().to_string();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        match record_kind_of(line) {
            Some(RecordKind::Snapshot) => match parse_archive_line(&display, line_no, line) {
                Ok(parsed) => {
                    let _ = seen_snapshot.insert(parsed.id.clone());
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
                            id: Some(delta.id),
                            detail: "delta appears before any snapshot for this id".to_string(),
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
                detail: "the `kind` field must be \"snapshot\", \"delta\", or absent".to_string(),
            }),
        }
    }
    Ok(())
}

/// The result of one archive log compaction pass.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct CompactReport {
    /// The log path that was compacted.
    pub path: PathBuf,
    /// Record lines before compaction.
    pub before_lines: usize,
    /// Record lines after compaction (with retention applied).
    pub after_lines: usize,
    /// Ids whose retained chains were evicted by retention, in eviction
    /// order (oldest effective ids first).
    pub evicted_ids: Vec<String>,
}

/// The archive dirty ratio of one log (Kafka `min.cleanable.dirty.ratio`
/// analogue), exactly per the documented formula:
/// `(deltas + superseded-records) / total lines`. A superseded snapshot is
/// any snapshot line that is not the last snapshot for its id; **every
/// delta counts as dirty** — that is the Kafka-like reading of "dirty", the
/// small mutation records amassed over the log's lifetime, whether or not
/// compaction retains them (a retained delta is still a `DeltaDirty`-class
/// segment; the ratio measures how much of the log is non-canonical, not
/// how much a chop would delete). Computed on a single O(file) walk —
/// doctor-safe.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when any line fails to parse (the ratio
/// of a corrupt log is undefined).
#[expect(
    clippy::cast_precision_loss,
    reason = "a ratio of line counts; usize counts never approach f64's 52-bit mantissa in practice"
)]
pub fn dirty_ratio(path: &Path) -> Result<f64, ArchiveError> {
    if !path.is_file() {
        return Ok(0.0);
    }
    let text = fs::read_to_string(path)?;
    let mut total = 0usize;
    let mut dirty = 0usize;
    let mut snapshot_count: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        match parse_archive_record(&path.display().to_string(), line_no, line)? {
            ParsedRecord::Snapshot(parsed) => {
                let count = snapshot_count.entry(parsed.id.clone()).or_insert(0);
                *count += 1;
                if *count > 1 {
                    dirty += 1; // a superseded snapshot (not the last)
                }
            }
            ParsedRecord::Delta(_) => {
                // Deltas are dirty by definition (they fold onto the log).
                dirty += 1;
            }
        }
    }
    if total == 0 {
        Ok(0.0)
    } else {
        Ok(dirty as f64 / total as f64)
    }
}

/// Compact one archive log: keep the LAST snapshot per id and every
/// delta after it (dropping superseded records — the append-log line order
/// is preserved so the fold semantics stay intact), apply retention
/// (oldest effective ids evicted first under `max_lines`, or ids whose
/// effective `updated_at` is older than `max_age_days`), and rewrite the
/// whole file through the validated temp+rename path under the
/// per-archive-path flock. Ids whose chain HAS a snapshot are retained
/// verbatim (byte-stable); chains with no snapshot at all (orphan deltas,
/// doctor-flagged) are kept verbatim too — folds cannot reconstruct them,
/// so they are never laundered or dropped.
///
/// Mixed-chain nuance: a delta that appears
/// BEFORE its id's FIRST snapshot in the same log is a pre-snapshot orphan
/// — it does NOT satisfy the "after the last snapshot" retain rule, so
/// compaction drops it, exactly as the read fold skips pre-snapshot deltas.
/// Only delta lines that follow the retained (last) snapshot survive.
///
/// # Errors
///
/// [`ArchiveError::InvalidRecord`] when any pre-existing line does not
/// parse (a corrupt log rejects compaction loudly);
/// [`ArchiveError::Io`] on filesystem errors.
#[expect(
    clippy::too_many_lines,
    reason = "one readable O(file) pass: parse -> register retained chains -> retention eviction -> temp+rename emit"
)]
pub fn compact_log(
    vault: &Vault,
    path: &Path,
    retention: &ArchiveRetention,
    now: &str,
) -> Result<CompactReport, ArchiveError> {
    // A parsed archive line carrying the fold-relevant id (snapshots and
    // deltas both join on it).
    struct Entry {
        line: String,
        is_snapshot: bool,
        id: String,
    }
    if !path.is_file() {
        return Ok(CompactReport {
            path: path.to_path_buf(),
            before_lines: 0,
            after_lines: 0,
            evicted_ids: Vec::new(),
        });
    }
    let _lock = crate::edit_batch::lock_archive_path(vault, path)?;
    let text = fs::read_to_string(path)?;

    // Parse every line up front (loud on corruption) into entries.
    let mut entries: Vec<Entry> = Vec::new();
    let mut last_snapshot_index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut snapshot_count: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    // The effective `updated_at` per id (the last record's `at` / the
    // snapshot's `updated_at`) — the fold's only input to retention age.
    // Compaction does NOT fold the full issue for retention (a 1M-line
    // log with many comment deltas would replay every mutation); the real
    // fold stays in the read path.
    let mut effective_updated: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut first_seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let line_no = entries.len() + 1;
        match parse_archive_record(&path.display().to_string(), line_no, line)? {
            ParsedRecord::Snapshot(parsed) => {
                let id = parsed.id.clone();
                let count = snapshot_count.entry(id.clone()).or_insert(0);
                *count += 1;
                last_snapshot_index.insert(id.clone(), entries.len());
                first_seen.entry(id.clone()).or_insert(entries.len());
                let _ = effective_updated.insert(id.clone(), parsed.updated_at.clone());
                entries.push(Entry {
                    line: line.to_string(),
                    is_snapshot: true,
                    id,
                });
            }
            ParsedRecord::Delta(delta) => {
                let id = delta.id.clone();
                let _ = effective_updated.insert(id.clone(), delta.at.clone());
                first_seen.entry(id.clone()).or_insert(entries.len());
                let _ = last_snapshot_index.entry(id.clone()).or_insert(0);
                let _ = snapshot_count.entry(id.clone()).or_insert(0);
                entries.push(Entry {
                    line: line.to_string(),
                    is_snapshot: false,
                    id,
                });
            }
        }
    }

    let before_lines = entries.len();

    // Retained = last snapshot per id + deltas after it; orphan-only chains
    // (a delta whose id never had a snapshot) are retained verbatim.
    let mut retained: Vec<usize> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if entry.is_snapshot {
            if last_snapshot_index.get(&entry.id) == Some(&idx)
                && snapshot_count.get(&entry.id).copied().unwrap_or(0) > 0
            {
                // This is the LAST snapshot for the id — but only when the
                // id had at least two entries total? No: a single snapshot
                // is also the last. Retained.
                retained.push(idx);
            }
        } else {
            // Delta: retained when it is after the id's last snapshot, or
            // when the id never had a snapshot (orphan chain, kept).
            let has_snapshot = snapshot_count.get(&entry.id).map_or(0, |c| *c) > 0;
            let after_last = last_snapshot_index.get(&entry.id).is_some_and(|i| idx > *i);
            if !has_snapshot || after_last {
                retained.push(idx);
            }
        }
    }

    // Retention: oldest effective ids (by first-seen order) are examined
    // first for age eviction, then the line cap evicts whole retained
    // chains until the count is at or under the cap.
    let mut kept_by_line: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for &idx in &retained {
        kept_by_line
            .entry(entries[idx].id.clone())
            .or_default()
            .push(idx);
    }
    let ids_in_order: Vec<String> = {
        let mut ids: Vec<String> = first_seen.keys().cloned().collect();
        ids.sort_by_key(|id| first_seen[id]);
        ids
    };
    let mut evicted: Vec<String> = Vec::new();

    // Age eviction first (age is intrinsic; the line cap then applies to
    // whatever survives).
    let mut candidates: Vec<String> = if let Some(max_age_days) = retention.max_age_days {
        // Compare timestamps as RFC3339 instants (chrono), NOT lexically:
        // lexical comparison is only safe for a uniform offset/format, and
        // a hand-edited record could carry any offset. Unparseable records
        // fall back to the lexical comparison (kept, not spuriously aged).
        let cutoff = chrono::DateTime::parse_from_rfc3339(now).ok().map(|now| {
            let days = i64::try_from(max_age_days).unwrap_or(i64::MAX);
            now - chrono::Duration::days(days)
        });
        match cutoff {
            Some(cutoff) => ids_in_order
                .into_iter()
                .filter_map(|id| {
                    let is_old = effective_updated.get(&id).is_some_and(|updated| {
                        match chrono::DateTime::parse_from_rfc3339(updated) {
                            // Both parse: strict instant comparison.
                            Ok(updated_dt) => updated_dt < cutoff,
                            // Retained record unparseable: lexical fallback
                            // against the cutoff rendered in the same
                            // canonical UTC form.
                            Err(_) => {
                                updated.as_str()
                                    < cutoff
                                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                                        .as_str()
                            }
                        }
                    });
                    if is_old {
                        evicted.push(id);
                        None
                    } else {
                        Some(id)
                    }
                })
                .collect(),
            None => ids_in_order,
        }
    } else {
        ids_in_order
    };

    if let Some(max_lines) = retention.max_lines {
        let mut total = kept_by_line.values().map(Vec::len).sum::<usize>();
        candidates.retain(|id| {
            if total <= max_lines {
                true
            } else {
                match kept_by_line.get(id) {
                    Some(chain) if !chain.is_empty() => {
                        total -= chain.len();
                        evicted.push(id.clone());
                        false
                    }
                    _ => true,
                }
            }
        });
    }
    evicted.dedup();

    // Emit retained lines in the original file order.
    let mut kept_indices: Vec<usize> = retained
        .into_iter()
        .filter(|&idx| !evicted.iter().any(|id| id == &entries[idx].id))
        .collect();
    kept_indices.sort_unstable();
    let mut output = String::with_capacity(text.len());
    for &idx in &kept_indices {
        output.push_str(&entries[idx].line);
        output.push('\n');
    }
    crate::edit_batch::write_atomic_prefixed(path, &output, "nask-archive")?;

    let after_lines_count = output.lines().filter(|l| !l.trim().is_empty()).count();
    // Pending-journal emission: the retained ids
    // upsert (re-read the effective record), the retention-evicted ids
    // delete (record gone → delete-only) — AFTER the rewrite has
    // persisted: a journal failure NEVER fails the
    // completed mutation; the index fingerprint is the net). A
    // no-op compaction (nothing dropped, nothing evicted) changes no
    // effective record, so no journal entries are emitted; otherwise all
    // ops land in ONE coalesced pending.json write (never one rewrite per
    // id — the perf pin).
    if after_lines_count != before_lines || !evicted.is_empty() {
        let kept: std::collections::HashSet<usize> = kept_indices.into_iter().collect();
        let mut surviving_ids: Vec<String> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (idx, entry) in entries.iter().enumerate() {
            if kept.contains(&idx) && seen.insert(entry.id.clone()) {
                surviving_ids.push(entry.id.clone());
            }
        }
        let vault_rel = path
            .strip_prefix(&vault.root)
            .unwrap_or(path)
            .to_string_lossy()
            .to_string();
        let mut journal_ops: Vec<(String, JournalOp)> =
            Vec::with_capacity(surviving_ids.len() + evicted.len());
        for id in &surviving_ids {
            journal_ops.push((format!("{vault_rel}#{id}"), JournalOp::Upsert));
        }
        for id in &evicted {
            journal_ops.push((format!("{vault_rel}#{id}"), JournalOp::Delete));
        }
        journal_record_many(vault, &journal_ops);
    }

    Ok(CompactReport {
        path: path.to_path_buf(),
        before_lines,
        after_lines: after_lines_count,
        evicted_ids: evicted,
    })
}

/// One pending-journal index op: the payload value
/// under `entries` in `.nask/index/pending.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalOp {
    /// The index entry is current — re-read the effective record.
    Upsert,
    /// The index entry does not exist — remove it.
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
