// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! In-repo issue tracking: statuses, priorities, labels, comments,
//! dependencies, epics, History section.
//!
//! Issues are typed docs under `issues/`, stored **one directory per
//! status** (`issues/open/<id>.md`, `issues/blocked/...`) so state is
//! visible in `git status` and moves are plain renames — statuses, priorities,
//! labels, close/reopen, and an appended History section. Issues live on the
//! working branch and travel with the code (design choice: no separate
//! backlog branch). Closed issues compact on close into the JSONL archive
//! (`issues/.archive/closed.jsonl`, see [`crate::archive`]); deleted
//! issues compact into `issues/.archive/trash.jsonl`.
//!
//! # File format
//!
//! An issue is Markdown with YAML frontmatter (fields: `id`, `title`,
//! `status`, `priority`, `labels`, `created_at`, `updated_at`) followed
//! by `## Description` (free markdown) and `## History` (append-only,
//! tool-managed `- <ts> <action>` bullets). Archive records carry the
//! same fields as JSON lines (plus the archive-side canonical-line hash
//! marker, see [`crate::archive`]).
//!
//! Integrity is git-native: md files carry no per-file content hash —
//! git content addressing, history, and diff cover modification
//! detection. The JSONL archive keeps
//! its own write-side canonical-line hash (see [`crate::archive`]).
//!
//! # Layout (per-status subdirectories)
//!
//! `issues/` contains one subdirectory per MACHINE-REACHABLE status
//! (`sequence ∪ custom ∪ {blocked, deferred, closed}`; a free-form
//! vault scaffolds every status), each carrying a
//! `.gitkeep` so empty status dirs stay trackable. Existing vaults keep
//! their extra dirs — materialisation is additive and never prunes.
//! [`create_issue`] writes into `issues/open/`; [`write_issue`] is the
//! canonical writer and moves the file when the status changed. Lookups
//! ([`read_issue`], [`find_issue_path`], [`list_issues`]) walk the whole
//! tree. Loose files (directly in `issues/`, outside a status
//! subdirectory) are detected by [`layout_findings`] and normalized by
//! [`fix_layout`] (driven by `nask doctor --fix`).
//!
//! # Status transitions
//!
//! The FSM (vault config `status_fsm`, on by default) governs checked
//! transitions — use [`Issue::set_status_checked`] and
//! [`Issue::close_checked`] — see [`crate::workflow`]. With an explicit
//! `status_fsm: false` opt-out, transitions are free-form: any status can
//! move to any other status, including to `closed`. The only restriction
//! is that a `closed` issue cannot move to another status directly — use
//! [`Issue::reopen`] first.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use thiserror::Error;

use crate::vault::VaultError;

/// Lifecycle status of an issue. Serialized `snake_case`.
///
/// The five base statuses (`open`, `in_progress`, `blocked`, `deferred`,
/// `closed`) form the base machine; the five custom statuses
/// (`review`, `needs_changes`, `fix`, `re_review`, `integrate`) are the
/// review-as-state statuses used when the FSM is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
    /// Open and actionable.
    Open,
    /// Work is in progress.
    InProgress,
    /// Submitted for review (review-as-state FSM).
    Review,
    /// Review requested changes; awaiting fixes.
    NeedsChanges,
    /// Fixing review findings.
    Fix,
    /// Fixed; re-check requested.
    ReReview,
    /// Approved; ready to close or merge.
    Integrate,
    /// Blocked by a dependency.
    Blocked,
    /// Deferred to a later date.
    Deferred,
    /// Done; closed with a reason.
    Closed,
}

/// Every known status, in layout order: the subdirectory skeleton under
/// `issues/` is built from this list (base statuses + FSM custom statuses).
pub const ALL_STATUSES: &[IssueStatus] = &[
    IssueStatus::Open,
    IssueStatus::InProgress,
    IssueStatus::Review,
    IssueStatus::NeedsChanges,
    IssueStatus::Fix,
    IssueStatus::ReReview,
    IssueStatus::Integrate,
    IssueStatus::Blocked,
    IssueStatus::Deferred,
    IssueStatus::Closed,
];

impl fmt::Display for IssueStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Review => "review",
            Self::NeedsChanges => "needs_changes",
            Self::Fix => "fix",
            Self::ReReview => "re_review",
            Self::Integrate => "integrate",
            Self::Blocked => "blocked",
            Self::Deferred => "deferred",
            Self::Closed => "closed",
        };
        f.write_str(s)
    }
}

impl FromStr for IssueStatus {
    type Err = IssueError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "in_progress" => Ok(Self::InProgress),
            "review" => Ok(Self::Review),
            "needs_changes" => Ok(Self::NeedsChanges),
            "fix" => Ok(Self::Fix),
            "re_review" => Ok(Self::ReReview),
            "integrate" => Ok(Self::Integrate),
            "blocked" => Ok(Self::Blocked),
            "deferred" => Ok(Self::Deferred),
            "closed" => Ok(Self::Closed),
            other => Err(IssueError::Parse(format!("unknown status: {other:?}"))),
        }
    }
}

/// The issue's relative-prioritisation value: the named, ordered set (High … PriorityUnassigned). Declaration order is rank order — High is the most urgent and the explicit PriorityUnassigned sentinel ranks lowest. An absent frontmatter value parses as PriorityUnassigned: absence and the sentinel are one state. The set is fixed by the core and mirrored by the vault's issue_fields: declaration.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
pub enum Priority {
    /// Do next.
    High,
    /// Ahead of the ordinary queue.
    Medium,
    /// The ordinary queue.
    Low,
    /// No relative-prioritisation claim (the default).
    #[default]
    PriorityUnassigned,
}

impl Priority {
    /// Every member, in declaration (rank) order.
    pub const ALL: [Self; 4] = [
        Self::High,
        Self::Medium,
        Self::Low,
        Self::PriorityUnassigned,
    ];

    /// The canonical stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low",
            Self::PriorityUnassigned => "PriorityUnassigned",
        }
    }

    /// The sort rank (declaration order, first = highest).
    #[must_use]
    pub const fn rank(self) -> u64 {
        match self {
            Self::High => 3,
            Self::Medium => 2,
            Self::Low => 1,
            Self::PriorityUnassigned => 0,
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Priority {
    type Err = IssueError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|value| value.as_str() == s)
            .ok_or_else(|| IssueError::InvalidPriority(s.to_string()))
    }
}

/// The structured JSON form of one history entry: `{"at": ...,
/// "action": ...}` — what the JSONL archive records carry (archive
/// v2). The in-memory and markdown form stays the plain string
/// `"<at> <action>"`; the serde boundary converts both ways. An entry
/// without a timestamp keeps `at` empty and the whole string in
/// `action` — round-trips byte-exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// The RFC3339 timestamp (the entry's first whitespace token).
    pub at: String,
    /// The action text (the rest of the entry).
    pub action: String,
}

/// The structured JSON form of one `## Subtasks` checklist item
/// (archive v2). Populated from the body at parse/compact
/// time; the markdown body stays the live source of truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtaskEntry {
    /// The item text (after the checkbox marker, trimmed).
    pub text: String,
    /// Whether the checkbox is checked (`- [x]`).
    pub done: bool,
}

/// Reserved issue frontmatter keys: tool-owned names whose
/// semantics live in struct fields (or body sections), excluded from the
/// `extra` passthrough so the render and the JSONL archive line can never
/// carry them twice (serde-flatten duplicate keys would otherwise emit
/// e.g. `status` twice). `subtasks`/`history`/`comments` in frontmatter
/// are not parseable into their body-section semantics anyway;
/// `slug`/`content_hash` are obsolete frontmatter keys whose derived
/// meaning lives elsewhere (slug is filename-side, `content_hash` is filename-side) — they stay dropped as before the passthrough existed.
/// `word_count` joins the list as another obsolete derived key from
/// earlier nask versions: it must
/// not resurface through the passthrough.
///
/// The list doubles as the FROZEN issue core for the nask.yaml
/// `issue_fields:` block: declaring any of these names is
/// rejected loudly as "not overridable" (schema.rs
/// [`crate::schema::SchemaConfig::load_from_config`]).
pub(crate) const RESERVED_ISSUE_KEYS: &[&str] = &[
    "id",
    "title",
    "type",
    "parent",
    "project",
    "status",
    "priority",
    "labels",
    "created_at",
    "updated_at",
    "related_issues",
    "supersedes",
    "superseded_by",
    "blocked_by",
    "blocks",
    "linked_commits",
    "subtasks",
    "history",
    "comments",
    "slug",
    "body",
    "content_hash",
    "word_count",
    // The archive record-kind discriminator: archive-level
    // metadata, never issue state — it must not leak into `extra` (that
    // would break byte-identity of effective-record reads).
    "kind",
];

/// A parsed issue. `history` holds `- <ts> <action>` entries without the
/// bullet prefix; `body` holds the `## Description` markdown.
///
/// The serde impls back the JSONL archive lines ([`crate::archive`]):
/// serialization is struct order with the `type` key spelled without the
/// raw-identifier prefix. `history` serializes as structured
/// `{at, action}` objects (archive v2) and deserializes the structured
/// objects back into the flat strings; `subtasks` serializes the
/// checklist state parsed out of the body (absent when empty). The
/// archive's canonical-line hash marker is NOT part of this struct — it
/// is appended by [`crate::archive::archive_line`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// The issue id (`PREFIX-<base36>`), also the file stem prefix.
    pub id: String,
    /// The issue title from the `title` frontmatter field.
    pub title: String,
    /// The issue type (`task`, `bug`, `epic`, ...) from the mandatory
    /// `type` frontmatter field — a missing or empty value is a loud
    /// parse error ([`IssueError::Parse`]).
    #[serde(rename = "type")]
    pub r#type: String,
    /// The `parent` frontmatter link (the hierarchy edge). `None` for
    /// root issues.
    pub parent: Option<String>,
    /// The `project` frontmatter field — optional unless `projects:` is
    /// configured in `nask.yaml`, in which case it is required and
    /// lint-enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The lifecycle status; the subdirectory under `issues/` is named
    /// after it (see [`IssueStatus`]).
    pub status: IssueStatus,
    /// The relative-prioritisation value (`High` … `PriorityUnassigned`);
    /// an absent frontmatter field parses as `PriorityUnassigned`.
    #[serde(default)]
    pub priority: Priority,
    /// The labels from the `labels` frontmatter field.
    pub labels: Vec<String>,
    /// RFC3339.
    pub created_at: String,
    /// RFC3339; bumped on every mutation.
    pub updated_at: String,
    /// The `## Description` markdown body.
    pub body: String,
    /// `- <ts> <action>` entries without the bullet prefix. The JSONL
    /// representation is structured (`history: [{at, action}]`, archive
    /// v2).
    #[serde(
        serialize_with = "serialize_history",
        deserialize_with = "deserialize_history"
    )]
    pub history: Vec<String>,
    /// The `## Subtasks` checklist state (text + checked flag), parsed
    /// out of the body — the archive record's structured view of the
    /// section. Absent from archive lines when the issue
    /// has no checklist (records without the field default to empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<SubtaskEntry>,
    /// Related issue ids from the `related_issues` frontmatter field
    /// (ID-based, compaction-stable; tool-managed). Absent → empty;
    /// empty lists are omitted from serialization so link-less issues
    /// stay byte-stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_issues: Vec<String>,
    /// Superseded ids from the `supersedes` frontmatter field (the
    /// directed edge of a decision/ADR chain; ID-based, acyclic,
    /// tool-managed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// Superseding ids from the `superseded_by` frontmatter field (the
    /// inverse of [`Issue::supersedes`]; ID-based, tool-managed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_by: Vec<String>,
    /// Blocked-by ids from the `blocked_by` frontmatter field (the
    /// outbound edge of the dependency pair; ID-based, tool-managed,
    /// mirror-maintained with the target's [`Issue::blocks`]). Cycles
    /// are legal writes — `doctor` flags them; only self-edges are
    /// rejected at the operation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// Blocking ids from the `blocks` frontmatter field (the inverse of
    /// [`Issue::blocked_by`]; ID-based, tool-managed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    /// The threaded `## Comments` section (element headings
    /// `### comment-<id>` / `#### comment-<id>`, each followed by an
    /// attribution line and a verbatim markdown body — ids `c1…`, replies
    /// `c1-r1…` one level deep; the same shape as doc comments, see
    /// [`crate::comment`]). Rendered after `## History`;
    /// absent from the document and from archive lines when empty, so
    /// issues written before the field existed stay byte-stable and old
    /// JSONL records parse unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<crate::comment::DocComment>,
    /// The stable slug derived from the title at creation time — used in
    /// the filename (`<ID>-<slug>.md`) but never stored in frontmatter.
    /// Serialized in JSONL archive records so reopen
    /// preserves the slug. Empty for legacy issues.
    #[serde(default)]
    pub slug: String,
    /// Git commits linked to this issue, captured at close time
    /// (static capture for archive portability). Each entry is
    /// `{sha, subject, date}`. Absent → `None`; `None` is omitted
    /// from serialization so issues with no linked commits stay
    /// byte-stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_commits: Option<Vec<crate::git_links::LinkedCommit>>,
    /// Hand-added frontmatter keys not in the `RESERVED_ISSUE_KEYS` list,
    /// captured at parse in encounter order and re-emitted after the
    /// known keys at render — the lossy round-trip fix:
    /// hand-added issue fields survive every mutation. The serde flatten
    /// makes the keys ride the JSONL archive record for free (unknown
    /// keys are ignored by archive readers, so records stay backward
    /// compatible). Empty when the issue has no hand-added keys — the
    /// markdown and archive output are then byte-identical to the
    /// pre-passthrough form. Insertion-ordered
    /// (`serde_yaml::Mapping` is IndexMap-backed): the first mutation
    /// normalizes key position (after the known keys) but preserves
    /// relative order. The custom deserializer drops the reserved keys,
    /// so an archive record that carries e.g. a stale `content_hash`
    /// marker never resurfaces it into the canonical line.
    #[serde(
        flatten,
        deserialize_with = "deserialize_extra",
        skip_serializing_if = "Mapping::is_empty",
        default
    )]
    pub extra: serde_yaml::Mapping,
}

/// Deserialize the `extra` passthrough at the serde boundary (the JSONL
/// archive records): collect the keys not consumed by struct fields and
/// drop the ones in [`RESERVED_ISSUE_KEYS`]. The markdown
/// parser filters by hand; the archive path filters here so a record
/// carrying a stale tool-owned key (e.g. an old `content_hash` marker)
/// never resurfaces it into the canonical line.
fn deserialize_extra<'de, D>(deserializer: D) -> Result<Mapping, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Mapping::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter(|(key, _)| {
            matches!(key, Value::String(s) if !RESERVED_ISSUE_KEYS.contains(&s.as_str()))
        })
        .collect())
}

/// Serialize the history entries as structured `{at, action}` objects
/// (archive v2). The conversion is a first-space split, so the reverse
/// join reproduces every entry byte-exactly.
fn serialize_history<S: serde::Serializer>(
    entries: &[String],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let structured: Vec<HistoryEntry> = entries
        .iter()
        .map(String::as_str)
        .map(history_to_json)
        .collect();
    structured.serialize(serializer)
}

/// Deserialize history entries from the v2 structured `{at, action}`
/// objects (the JSONL archive form). The in-memory form stays the flat
/// string.
fn deserialize_history<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let entries = Vec::<HistoryEntry>::deserialize(deserializer)?;
    Ok(entries.into_iter().map(history_from_json).collect())
}

/// The structured JSON form of one history string: the first
/// whitespace-separated token is `at`, the rest is `action`. The
/// inverse of [`history_from_json`] — the two compose to the identity.
fn history_to_json(entry: &str) -> HistoryEntry {
    match entry.split_once(' ') {
        Some((at, action)) => HistoryEntry {
            at: at.to_string(),
            action: action.to_string(),
        },
        None => HistoryEntry {
            at: String::new(),
            action: entry.to_string(),
        },
    }
}

/// The flat history string of one structured entry: `"<at> <action>"`
/// (or just the action when `at` is empty). The inverse of
/// [`history_to_json`].
fn history_from_json(entry: HistoryEntry) -> String {
    if entry.at.is_empty() {
        entry.action
    } else {
        format!("{} {}", entry.at, entry.action)
    }
}

/// Errors from parsing and mutating issues.
#[derive(Debug, Error)]
pub enum IssueError {
    /// The file is malformed (missing frontmatter, bad YAML, bad values,
    /// missing `## Description`, unparseable timestamp).
    #[error("parse error: {0}")]
    Parse(String),
    /// The vault config (`nask.yaml`) is malformed — a shape or key
    /// problem, not a document parse failure.
    #[error("config error: {0}")]
    Config(String),
    /// A required frontmatter field is absent.
    #[error("missing field: {0}")]
    MissingField(&'static str),
    /// The value is not a member of the priority set.
    #[error("invalid priority {0:?}: expected one of High, Medium, Low, PriorityUnassigned")]
    InvalidPriority(String),
    /// The label to remove is not on the issue (a silent
    /// no-op would hide the typo — the error names the missing label
    /// and the labels the issue actually carries).
    #[error("label {label:?} not found on this issue (labels: {present})")]
    UnknownLabel {
        /// The missing label.
        label: String,
        /// The labels the issue actually carries.
        present: String,
    },
    /// A status transition that is not allowed.
    #[error("invalid status transition: {0}")]
    InvalidStatusTransition(String),
    /// An FSM transition rule was violated; the message is in `FSM: ...`
    /// form (`FSM: cannot skip from ...`) and is printed bare.
    #[error("{0}")]
    Fsm(String),
    /// Close was requested without a reason.
    #[error("close reason must not be empty")]
    EmptyReason,
    /// A caller-supplied value that must stay on a single line carries a
    /// line break: the History renderer emits one `- ` list item per
    /// action and the parser accepts only `- ` items, so a raw break
    /// would render an entry the materialized issue cannot parse.
    /// The shared line-safety guard's variant.
    #[error(transparent)]
    LineBreak(#[from] crate::line_safety::LineBreakViolation),
    /// Close was requested while subtasks remain unchecked.
    #[error("cannot close: {0} subtask(s) unchecked (use --force to close anyway)")]
    UncheckedSubtasks(usize),
    /// Close was requested while the issue still has open blockers
    /// (`deps.close_gating: block`); the refusal names them.
    #[error(
        "cannot close: open blocker(s): {} (use --force to close anyway)",
        blockers.join(", ")
    )]
    OpenBlockers {
        /// The open blocker ids, in `blocked_by` source order.
        blockers: Vec<String>,
    },
    /// The whole-container `body` write was requested without the
    /// dedicated opt-in: it replaces the whole `## Description` content
    /// container and destroys every sibling section inside it, so it is
    /// refused unless the caller passes `allow_replace`. `force` is the
    /// close guard-rail's bypass — a separate axis that does not open
    /// this write.
    #[error(
        "refusing the whole-container body replacement: body replaces the whole \
         ## Description content container and destroys every sibling section inside \
         it (frontmatter, ## History, and ## Comments are the only protected \
         regions). Pass allow_replace (the CLI flag is --allow-replace) to confirm \
         the wholesale replacement, or make a non-destructive write instead: a \
         section-scoped edit write, or a relationships op (related_* / \
         supersedes_*) for links, or the comments tool (op: add) for comments."
    )]
    BodyReplaceNotAllowed,
    /// Materialize-on-edit was denied by the archive config
    /// (`archive.hydrate_statuses`): the issue's status is not
    /// allowed to hydrate to a markdown file.
    #[error("hydration denied: {0}")]
    Hydration(String),
    /// No issue matches the given id or path.
    #[error("issue not found: {0}")]
    NotFound(String),
    /// The shared resolver could not name one document for a reference the
    /// issue family was asked to place: more than one candidate shares the
    /// name. The wrapped error carries every candidate.
    #[error(transparent)]
    Resolve(#[from] crate::target::TargetError),
    /// The operation addresses a path the vault's `managed_paths:`
    /// register declares. The register entry owns the repository-authored
    /// file: trash destroys that identity and nothing inside nask can
    /// bring it back, so the operation is refused by name.
    #[error(
        "{operation} does not apply to a registered file: {path} is declared in \
         managed_paths in nask.yaml"
    )]
    Registered {
        /// The refused operation (`delete` / `restore`).
        operation: &'static str,
        /// The caller's path as supplied.
        path: String,
    },
    /// The issue is trashed (deleted): a versioned write or an
    /// edit-path materialization refuses a deleted issue outright
    /// (`delete` preserves the fold, so token equality
    /// cannot discriminate a write intent from a delete). The sanctioned
    /// reversal is `restore` (versionless), which rehydrates the
    /// record and prunes it; writes then bind the live file again.
    #[error(
        "issue {id} is trashed: writes refuse a deleted issue — restore it first \
         (restore / the restore tool), then write against the live file"
    )]
    Trashed {
        /// The trashed issue id.
        id: String,
    },
    /// A live markdown file already exists for this id (the restore
    /// clobber guard: restore refuses to overwrite a re-created issue).
    #[error("issue already exists: {0}")]
    Exists(String),
    /// The resolved file's frontmatter `id` changed between the pre-lock
    /// read and the under-lock re-read: the per-issue key covers the id it
    /// was acquired for, not the bytes now at the path, so proceeding would
    /// mutate a file under a key no writer shares. The operation refuses
    /// loudly; the caller re-reads and retries.
    #[error(
        "the issue at {target} changed its frontmatter id while the per-issue key \
         was acquired (locked {expected}, found {found}) — re-read and retry"
    )]
    IdentityChanged {
        /// The resolved file's path, vault-root-relative.
        target: String,
        /// The id the key was acquired for.
        expected: String,
        /// The id the under-lock bytes carry.
        found: String,
    },
    /// An issue type that is not configured in the vault's `types:` map;
    /// the message carries the valid types.
    #[error("unknown issue type: {0} (valid: {1})")]
    UnknownType(String, String),
    /// A create named a type-adjacent issue template (`story`,
    /// `subtask`) that the vault's type map does not declare
    /// — the bundled body is not shipped and the type must never
    /// silently fall back to the default.
    /// The message names the declared types and the remedy.
    #[error(
        "template {template:?} is type-adjacent but not a declared issue type \
         (valid types: {valid}); declare it in nask.yaml or use a declared \
         type's template"
    )]
    TypeAdjacentTemplate {
        /// The type-adjacent template name that is not a declared type.
        template: String,
        /// The vault's declared types (comma-separated, sorted).
        valid: String,
    },
    /// A type change was rejected because the current status is not
    /// reachable in the target type's machine (Jira's "move" pattern).
    #[error("type change rejected: {0}")]
    TypeChange(String),
    /// A hierarchy rule was violated (leaf parent, missing parent, ...).
    #[error("hierarchy: {0}")]
    Hierarchy(String),
    /// An I/O error occurred while reading or writing an issue file.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// An archive file could not be read while minting an id. The archive
    /// is the id ledger, so the file is named: the mint refuses rather
    /// than running without the closed ids it holds.
    #[error("cannot read archive file {path}: {source}")]
    ArchiveRead {
        /// The unreadable archive file.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// No collision-free id could be generated for a new issue
    /// (the vault was scanned and every candidate id was
    /// already in use).
    #[error("could not generate a collision-free id after {0} attempts")]
    IdGeneration(usize),
    /// A mutation precondition failed (the ONE policy seam,
    /// [`crate::mutation`]): the caller's version token was required and
    /// absent (`precondition_required`) or supplied and stale
    /// (`precondition_failed`). Carries the current token and the named
    /// recovery call; the message wording ("you sent" names the
    /// CALLER's token first) lives in the seam.
    #[error(transparent)]
    Precondition(#[from] crate::mutation::PreconditionError),
    /// A filesystem walk failed (delegated from [`crate::index`]).
    #[error("index error: {0}")]
    Index(#[from] crate::index::IndexError),
    /// `sort_issues` was given a column outside the shared `issue list`
    /// sort surface; the message lists the valid columns.
    #[error("unknown sort column {column:?} (expected {valid})")]
    UnknownSortColumn {
        /// The requested column.
        column: String,
        /// The valid columns, comma-separated.
        valid: String,
    },
    /// A repair kept landing files up to its fixpoint bound: the finding
    /// set is not shrinking, so something is re-creating it underneath the
    /// repair. The run stops loudly (doctor exits 2) instead of looping.
    #[error(
        "repair did not reach a fixpoint within {bound} passes: the issue tree is changing \
         underneath the repair — re-run once the tree is quiescent"
    )]
    RepairNotConverging {
        /// The pass bound the run exhausted (`initial findings + 1`).
        bound: usize,
    },
}

impl From<crate::ids::IdsError> for IssueError {
    fn from(error: crate::ids::IdsError) -> Self {
        match error {
            crate::ids::IdsError::Io(io) => IssueError::Io(io),
            crate::ids::IdsError::ArchiveRead { path, source } => {
                IssueError::ArchiveRead { path, source }
            }
            crate::ids::IdsError::Exhausted(attempts) => IssueError::IdGeneration(attempts),
            // A rejected config key is a parse-level failure (the write
            // path must not guess id width).
            crate::ids::IdsError::Config(message) => IssueError::Parse(message),
        }
    }
}

impl From<VaultError> for IssueError {
    fn from(error: VaultError) -> Self {
        match error {
            // A malformed vault config is its own failure mode: a shape or
            // key problem, not a document parse error.
            VaultError::Config(message) => IssueError::Config(message),
            VaultError::Io(io) => IssueError::Io(io),
            other => IssueError::Io(std::io::Error::other(other.to_string())),
        }
    }
}

impl From<crate::archive::ArchiveError> for IssueError {
    fn from(error: crate::archive::ArchiveError) -> Self {
        match error {
            crate::archive::ArchiveError::Io(io) => IssueError::Io(io),
            crate::archive::ArchiveError::Json(json) => IssueError::Parse(json.to_string()),
            crate::archive::ArchiveError::Config(message)
            | crate::archive::ArchiveError::Usage(message) => IssueError::Parse(message),
            crate::archive::ArchiveError::InvalidRecord {
                path,
                line,
                message,
            } => IssueError::Parse(format!("{path}:{line}: {message}")),
            crate::archive::ArchiveError::Issue(issue) => issue,
            crate::archive::ArchiveError::Subtask(error) => IssueError::Parse(error.to_string()),
            crate::archive::ArchiveError::LineBreak(error) => IssueError::LineBreak(error),
            crate::archive::ArchiveError::NotFound(id) => IssueError::NotFound(id),
            crate::archive::ArchiveError::Trashed(id) => IssueError::Trashed { id },
            crate::archive::ArchiveError::StaleVersion {
                target,
                expected,
                actual,
            } => IssueError::Precondition(crate::mutation::PreconditionError::failed(
                &target, &expected, &actual,
            )),
            crate::archive::ArchiveError::Index(index) => IssueError::Index(index),
            crate::archive::ArchiveError::NotClosed { id, status } => IssueError::Parse(format!(
                "refusing to archive {id}: status is {status}; only closed issues are archived"
            )),
            crate::archive::ArchiveError::Verification(id) => IssueError::Parse(format!(
                "archive verification failed: no closed record for {id} after compaction"
            )),
            crate::archive::ArchiveError::LiveFileExists { id, .. } => IssueError::Exists(id),
            crate::archive::ArchiveError::Hydration(message) => IssueError::Hydration(message),
        }
    }
}

/// A doctor-visible layout inconsistency between an issue file's location
/// and its frontmatter status.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct LayoutFinding {
    /// The offending file.
    pub path: PathBuf,
    /// The issue id (file stem).
    pub id: String,
    /// The frontmatter `status` value the file declares.
    pub status: String,
    /// What is wrong.
    pub kind: LayoutFindingKind,
}

/// The two layout problems `doctor` can detect and repair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub enum LayoutFindingKind {
    /// The file sits directly in `issues/` (outside a status subdirectory).
    FlatLayout,
    /// The file sits in `issues/<dir>/` but declares a different status.
    DirStatusMismatch,
}

/// Create an issue file under `<vault>/issues/<initial>/` and return the
/// parsed result, using the vault's default type and no parent. The id is
/// `<prefix>-<6 base36 chars>` (vault `prefix:`, default `NASK`)
/// derived from the full 128-bit sha256 digest of the title and
/// timestamp, collision-checked against every existing issue/doc/archive
/// id with re-derivation on conflict. The status starts at the type's
/// `initial` (per the `types:` config), priority at
/// `PriorityUnassigned`. The per-status subdirectory skeleton is ensured
/// on first create.
///
/// # Errors
///
/// - [`IssueError::Parse`] when the title is empty or the vault type
///   machine is misconfigured.
/// - [`IssueError::UnknownType`] when the vault has no default type.
/// - [`IssueError::IdGeneration`] when no collision-free id could be
///   derived.
/// - [`IssueError::Io`] when the file cannot be written.
pub fn create_issue(
    vault: &crate::vault::Vault,
    title: &str,
    body: Option<&str>,
) -> Result<Issue, IssueError> {
    let machine = vault
        .type_machine()
        .map_err(|error| IssueError::Parse(format!("config error: {error}")))?;
    let default_type = machine.default_type().to_string();
    create_issue_typed(vault, title, body, &default_type, None)
}

/// Create an issue of `issue_type` (validated against the vault's
/// `types:` map), optionally linked to `parent`. The status starts at the
/// type's `initial`, and the file lands in the matching status
/// subdirectory. A `parent` must exist (id aliases resolve to the
/// canonical id, which is stored) and must not be a leaf-type issue
/// (any type may parent except leaf); a trash-only record is rejected;
/// a leaf-type issue itself requires a `parent` (leaf types are
/// child-only).
///
/// # Errors
///
/// - [`IssueError::Parse`] when the title is empty or the vault type
///   machine is misconfigured.
/// - [`IssueError::UnknownType`] when `issue_type` is not configured.
/// - [`IssueError::Hierarchy`] when `parent` does not exist, is a
///   trashed issue, or is a leaf-type issue; or when the new issue is a
///   leaf type without a parent.
/// - [`IssueError::Io`] when the file cannot be written.
pub fn create_issue_typed(
    vault: &crate::vault::Vault,
    title: &str,
    body: Option<&str>,
    issue_type: &str,
    parent: Option<&str>,
) -> Result<Issue, IssueError> {
    create_issue_full(vault, title, body, issue_type, parent, None, None)
}

/// Full create with optional `slug` override and `project` assignment.
/// See [`create_issue_typed`] for the base contract.
///
/// - `slug`: when `Some`, it must be sanitized (the caller validates);
///   when `None`, the slug is derived from the title.
/// - `project`: when `Some` and the vault has `projects:` configured, it
///   must be a known project name (validated by the caller); absent when
///   the vault has no multi-board config.
///
/// # Errors
///
/// Same as [`create_issue_typed`], plus:
/// - [`IssueError::Parse`] when the slug is empty after sanitization,
///   already in use, or the project is missing/unknown.
pub fn create_issue_full(
    vault: &crate::vault::Vault,
    title: &str,
    body: Option<&str>,
    issue_type: &str,
    parent: Option<&str>,
    slug_override: Option<&str>,
    project: Option<&str>,
) -> Result<Issue, IssueError> {
    create_issue_full_with_fields(
        vault,
        title,
        body,
        issue_type,
        parent,
        slug_override,
        project,
        None,
        &[],
        &[],
    )
}

/// Normalize a label list: trim each entry,
/// reject empties loudly, dedupe by exact value while preserving order.
/// ONE rule for both write paths — birth-state create and the
/// `issue_update` label loops on both transports — so a label written
/// anywhere is trimmed, non-empty, and member-matchable via
/// `tags:<label>` search. A label carrying a line break is refused by the
/// shared line-safety guard: the label paths build History
/// entries, and a raw break would render an entry the issue cannot
/// parse.
///
/// # Errors
///
/// [`IssueError::Parse`] when any label is empty or whitespace-only;
/// [`IssueError::LineBreak`] when any label carries a line break.
pub fn normalize_labels(labels: &[String]) -> Result<Vec<String>, IssueError> {
    let mut normalized: Vec<String> = Vec::with_capacity(labels.len());
    for label in labels {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return Err(IssueError::Parse("label must not be empty".to_string()));
        }
        crate::line_safety::validate_single_line("label", trimmed)?;
        if !normalized.iter().any(|existing| existing == trimmed) {
            normalized.push(trimmed.to_string());
        }
    }
    Ok(normalized)
}

/// Full create with `--field` values: the declared
/// `issue_fields:` block is enforced at create — reserved keys are
/// rejected loudly, declared `field_type`s are checked, and a declared
/// mandatory field missing from `fields` is a loud error listing every
/// missing field (nothing is written). Undeclared keys pass through
/// (the phase-1 `extra` passthrough carries them). Values are
/// already-parsed YAML scalars; the CLI/MCP layer owns the
/// `key=value` → `Value` parsing.
///
/// Birth-state `priority` and `labels` ride the same typed
/// surface `issue_update` uses — `priority` is the named set
/// ([`Priority`], defaulting to `PriorityUnassigned`), labels are
/// trimmed with empty values rejected and duplicates collapsing
/// ([`Issue::add_label`]'s no-op-on-existing semantics). The issue is
/// BORN with the values in its initial frontmatter: no history entries
/// are written for them (the create-then-update audit trail would be
/// synthetic) and the version token comes from the birth state. The raw
/// `fields` map keeps rejecting the tracker-owned keys — ownership
/// means the tracker's typed, validated parameters are the only
/// writers of these fields.
///
/// # Errors
///
/// Same as [`create_issue_full`], plus [`IssueError::Parse`] for a
/// reserved key, a declared `field_type` mismatch, an empty label, a
/// missing declared mandatory field, or a canonical render the parser
/// refuses — a refused create writes nothing.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the 7-arg create_issue_full with one added fields param; a builder struct would churn every call site for one parameter"
)]
#[expect(
    clippy::too_many_lines,
    reason = "create pipeline (project validation, type config, parent checks, id derivation, write) reads as one narrative"
)]
pub fn create_issue_full_with_fields(
    vault: &crate::vault::Vault,
    title: &str,
    body: Option<&str>,
    issue_type: &str,
    parent: Option<&str>,
    slug_override: Option<&str>,
    project: Option<&str>,
    priority: Option<Priority>,
    labels: &[String],
    fields: &[(String, serde_yaml::Value)],
) -> Result<Issue, IssueError> {
    if title.trim().is_empty() {
        return Err(IssueError::Parse(
            "issue title must not be empty".to_string(),
        ));
    }
    // Birth-state validation runs before any filesystem
    // work — a failed create writes nothing. `priority` is already a
    // parsed [`Priority`], so the set membership check lives at the
    // transport boundary.
    let birth_labels = normalize_labels(labels)?;
    let projects = vault.projects();
    let project = match (project, projects.as_ref()) {
        (Some(p), _) if p.trim().is_empty() => None,
        (Some(p), Some(valid)) => {
            let proj = p.trim();
            if !valid.iter().any(|name| name == proj) {
                return Err(IssueError::Parse(format!(
                    "unknown project {proj:?} (valid: {})",
                    valid.join(", ")
                )));
            }
            Some(proj.to_string())
        }
        (Some(p), None) => Some(p.trim().to_string()),
        (None, Some(_)) => {
            return Err(IssueError::Parse(
                "project is required when projects: is configured in nask.yaml".to_string(),
            ));
        }
        (None, None) => None,
    };

    let machine = vault
        .type_machine()
        .map_err(|error| IssueError::Parse(format!("config error: {error}")))?;
    let config = machine.machine_for(issue_type)?;
    if config.leaf && parent.is_none() {
        return Err(IssueError::Hierarchy(format!(
            "{issue_type} requires a parent (--parent <id>)"
        )));
    }
    // Canonicalize the parent edge at birth too — the
    // resolved id is stored (never a caller alias), trash-only records
    // are rejected, and non-NotFound read failures surface as
    // themselves (P3) instead of collapsing to not-found.
    let mut canonical_parent: Option<String> = None;
    if let Some(parent_id) = parent {
        let parent_issue = resolve_parent(vault, parent_id).map_err(|error| match error {
            IssueError::NotFound(_) => {
                IssueError::Hierarchy(format!("parent issue not found: {parent_id}"))
            }
            other => other,
        })?;
        let parent_config = machine.machine_for(&parent_issue.r#type).map_err(|_| {
            IssueError::Hierarchy(format!(
                "cannot create child: parent {} has no configured type",
                parent_issue.id
            ))
        })?;
        if parent_config.leaf {
            return Err(IssueError::Hierarchy(format!(
                "cannot create child: parent {} has leaf type '{}'",
                parent_issue.id, parent_issue.r#type
            )));
        }
        canonical_parent = Some(parent_issue.id);
    }
    let now = now_rfc3339();
    let id = crate::ids::generate_unique_id(
        vault,
        &format!("issue:{title}:{now}:{}", crate::ids::fresh_salt()),
    )?;

    let explicit_slug = slug_override.map(str::trim);
    let explicit_slugified = explicit_slug.map(crate::ids::slugify);
    // An EXPLICIT --slug that sanitizes to nothing — whitespace-only
    // ("   "), empty (""), or all-punctuation ("###") — is a user error
    // (the caller asked for a slug that cannot exist). A title-derived
    // slug that sanitizes to nothing is fine: a non-ASCII title
    // (Persian letters ARE alphanumeric) simply falls back to the
    // `<id>.md` filename, mirroring the doc side.
    if explicit_slugified.as_deref() == Some("") {
        return Err(IssueError::Parse(
            "slug is empty after sanitization (use ASCII alphanumerics and hyphens)".to_string(),
        ));
    }
    let slug = explicit_slugified
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::ids::slugify(title.trim()));
    // Uniqueness check: a title-derived slug colliding gets a -2, -3, ...
    // suffix (burst creates); an EXPLICIT --slug must be honored verbatim
    // — a collision is a loud error, never a silent rename.
    let status_dir = issue_status_dir(vault, project.as_deref(), config.initial);
    // The allocation below is a scan-then-write, and the two steps must be
    // ONE critical section: the path-keyed `.nask/locks/` flock on the
    // status directory is held for the whole rest of the create, so a
    // caller that enters the window — another thread, another one-operation
    // CLI process, the MCP server — either observes an earlier create's
    // file or waits for it. Reads take no lock, so only creates into this
    // status directory serialise; a genuinely taken slug still fails
    // loudly below.
    let _slug_lock = crate::edit_batch::lock_target_path(vault, &status_dir)?;
    let mut final_slug = slug.clone();
    if slug_override.is_none() {
        const MAX_SLUG_DISAMBIGUATE: usize = 100;
        for counter in 1..=MAX_SLUG_DISAMBIGUATE {
            let check = crate::ids::check_slug_unique(&status_dir, &final_slug, &id)?;
            if check.is_unique {
                break;
            }
            final_slug = format!("{slug}-{}", counter + 1);
        }
    }
    // Final check after disambiguation
    let check = crate::ids::check_slug_unique(&status_dir, &final_slug, &id)?;
    if !check.is_unique {
        return Err(IssueError::Parse(format!(
            "slug {final_slug:?} is already used by issue {} in {}",
            check.existing_id.as_deref().unwrap_or("?"),
            crate::graph::vault_relative_path(vault, &status_dir)
        )));
    }

    // The declared `issue_fields:` block is enforced at create (A2):
    // reserved keys rejected, declared field_types checked, declared
    // mandatory fields must all be present — nothing is written when the
    // enforcement fails.
    let mut extra = serde_yaml::Mapping::new();
    apply_issue_fields(vault, &mut extra, fields)?;

    let new_issue = Issue {
        id: id.clone(),
        title: title.trim().to_string(),
        r#type: issue_type.to_string(),
        parent: canonical_parent,
        project: project.clone(),
        status: config.initial,
        priority: priority.unwrap_or_default(),
        labels: birth_labels,
        created_at: now.clone(),
        updated_at: now,
        // A user-supplied body that already starts with the
        // canonical `## Description` heading is normalized at create —
        // the render prepends the heading, so a body carrying it would
        // otherwise produce two headings (MD024, lint-dirty by
        // construction).
        body: strip_leading_description_heading(body.unwrap_or_default()),
        history: Vec::new(),
        subtasks: Vec::new(),
        related_issues: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        comments: Vec::new(),
        slug: final_slug.clone(),
        linked_commits: None,
        extra,
    };
    let text = render_issue(&new_issue);
    let filename = crate::ids::issue_filename(&id, &final_slug);
    let path = issue_status_dir(vault, project.as_deref(), config.initial).join(&filename);
    // The render gate runs before the layout is scaffolded and before
    // any byte lands: a refused create leaves the vault untouched. The
    // gate is parseability PLUS the equality contract — on the create
    // path the constructed mapping is the source, so the render must
    // re-parse to it exactly; a parseable-but-lossy render (a nested
    // non-scalar key) is refused instead of stored restructured.
    crate::parse::refuse_unparseable_render(
        &id,
        parse_issue(&crate::graph::vault_relative_path(vault, &path), &text).err(),
    )
    .map_err(|error| IssueError::Parse(error.to_string()))?;
    let reparsed_frontmatter = match split_frontmatter(&text) {
        Some((frontmatter, _)) => serde_yaml::from_str::<serde_yaml::Mapping>(frontmatter)
            .map_err(|error| format!("invalid frontmatter: {error}")),
        None => Err("missing frontmatter".to_string()),
    };
    crate::parse::refuse_lossy_render(&id, &issue_frontmatter(&new_issue), reparsed_frontmatter)
        .map_err(|error| IssueError::Parse(error.to_string()))?;
    ensure_issue_layout_for(vault, project.as_deref())?;
    // The create path writes through the shared atomic writer
    // (a crash mid-write must never truncate the new issue file).
    crate::edit_batch::write_atomic(&path, &text)?;
    // The post-write read-back is the round-trip assertion: the bytes on
    // disk parse back to the issue just rendered.
    parse_issue(
        &crate::graph::vault_relative_path(vault, &path),
        &fs::read_to_string(&path)?,
    )
}

/// Apply `--field` values to an issue frontmatter `extra` mapping with
/// the declared-`issue_fields:` enforcement — the shared
/// create/update gate:
///
/// 1. A key in `RESERVED_ISSUE_KEYS` is rejected loudly as
///    tracker-owned (the tracker owns the fixed core; the rejection is
///    transport-neutral — the CLI flag name never appears
///    in the message, which MCP clients also see).
/// 2. A declared `field_type` is enforced on the value at set time
///    (mirrors the FRONTMATTER lint rule), and so is a declared closed
///    value set (`enum_values`): a value outside the set is rejected —
///    a non-string value included, since only a member string satisfies
///    the set.
/// 3. After the application, every declared mandatory field must be
///    present in `extra` — a missing one is a loud error listing every
///    missing field.
///
/// Undeclared keys pass through unconstrained (the phase-1 passthrough
/// carries them; the manifest model says undeclared = custom). The
/// values are already-parsed YAML scalars; the CLI/MCP layer owns the
/// `key=value` → `Value` parsing.
///
/// # Errors
///
/// [`IssueError::Parse`] when the `issue_fields:` block is malformed, a
/// key is reserved, a declared `field_type` or closed value set
/// mismatches, or a declared mandatory field is missing after the
/// application.
pub fn apply_issue_fields(
    vault: &crate::vault::Vault,
    extra: &mut serde_yaml::Mapping,
    fields: &[(String, serde_yaml::Value)],
) -> Result<(), IssueError> {
    let declared = vault
        .issue_fields_config()
        .map_err(|error| IssueError::Parse(format!("config error: {error}")))?;
    for (name, value) in fields {
        if RESERVED_ISSUE_KEYS.contains(&name.as_str()) {
            // Transport-neutral wording: the CLI flag name
            // must never reach MCP clients; the tracker-owned keys with
            // typed parameters on both frontends name them.
            let hint = match name.as_str() {
                "priority" | "labels" => " — set it via the typed priority/label parameters",
                _ => " — it is not settable via user fields",
            };
            return Err(IssueError::Parse(format!(
                "field {name:?} is tracker-owned{hint}"
            )));
        }
        if let Some(expected) = declared.get(name).and_then(|spec| spec.field_type)
            && !crate::conformance::value_matches_type(value, expected)
        {
            return Err(IssueError::Parse(format!(
                "field {name:?} must be a {expected}, got {}",
                crate::conformance::scalar_kind(value)
            )));
        }
        if let Some(allowed) = declared
            .get(name)
            .and_then(|spec| spec.enum_values.as_deref())
            && !crate::conformance::value_matches_enum(value, allowed)
        {
            let found = match value.as_str() {
                Some(text) => text.to_string(),
                None => crate::conformance::scalar_kind(value).to_string(),
            };
            return Err(IssueError::Parse(format!(
                "field {name:?} must be one of: {} (found {found})",
                allowed.join(", ")
            )));
        }
        extra.insert(Value::String(name.clone()), value.clone());
    }
    let missing: Vec<&str> = declared
        .iter()
        .filter(|(name, spec)| {
            spec.kind == crate::schema::FieldKind::Mandatory
                && !extra.contains_key(Value::String((*name).clone()))
        })
        .map(|(name, _)| name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(IssueError::Parse(format!(
            "missing mandatory field(s): {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

/// Resolve a caller-supplied parent reference to the issue a hierarchy
/// edge may point at: a live markdown issue first, then a CLOSED
/// archive record. Aliases (`<id>.md`, a vault path, the bare file
/// stem) resolve to the canonical id through the standard resolver. A
/// trash-only record is a distinct loud rejection — hierarchy edges
/// must not reference soft-deleted issues — and
/// parse/I-O failures surface as themselves; only an
/// id that resolves to nothing is [`IssueError::NotFound`], so each
/// seam can word its own missing-parent message.
///
/// # Errors
///
/// [`IssueError::NotFound`] when nothing resolves;
/// [`IssueError::Hierarchy`] when the only record is trashed;
/// [`IssueError::Io`] / [`IssueError::Parse`] / [`IssueError::Index`]
/// on read failures.
fn resolve_parent(vault: &crate::vault::Vault, raw: &str) -> Result<Issue, IssueError> {
    let id = normalize_id(raw);
    match find_issue_path(vault, id) {
        Ok(path) => {
            let text = fs::read_to_string(&path)?;
            parse_issue(&crate::graph::vault_relative_path(vault, &path), &text)
        }
        Err(IssueError::NotFound(_)) => {
            // Trash wins over closed (the `read_archived` order): a
            // deleted issue must not sneak back in through a stale
            // closed record.
            if crate::archive::read_trashed(vault, id)?.is_some() {
                return Err(IssueError::Hierarchy(format!(
                    "parent issue is trashed: {id} (restore it or pick another parent)"
                )));
            }
            if let Some(issue) = crate::archive::read_closed_archived(vault, id)? {
                return Ok(issue);
            }
            Err(IssueError::NotFound(raw.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// Reparent `issue` to `parent` — the hierarchy edge after create (the
/// `issue update --parent` seam, nd parity). The caller's reference is
/// resolved to its CANONICAL id FIRST: the resolved id
/// feeds every check, the no-op compare, the walked chain, and the
/// persisted `parent:` edge, so alias forms (`<id>.md`, a vault path,
/// the bare stem) can never bypass a guard or store an edge the
/// hierarchy cannot see. The parent-side validations mirror
/// [`create_issue_full_with_fields`]:
///
/// 1. A `Some(id)` must resolve; live markdown and closed-archive
///    records resolve (a closed parent stays a valid parent), while a
///    trash-only record is a distinct loud rejection.
/// 2. The parent must not be a leaf-type issue (leaf types are
///    child-only); the error names the parent-capable types.
/// 3. An issue cannot be its own parent (canonical compare).
/// 4. The new edge must not create a cycle: walking the parent chain
///    up from the resolved parent must never reach `issue` — each
///    stored link is resolved too, so alias forms already on disk
///    cannot defeat the guard, and the named path uses canonical ids.
///
/// `None` or an empty/whitespace id clears the edge (the CLI
/// `--parent ""` spelling; the wire's empty string) on a NON-leaf
/// issue. A clear on a LEAF-type issue is rejected: leaf types are
/// child-only and require a parent (the create-side symmetry), so the
/// error names the type and the remedy — reparenting away
/// (`Some(<other parent>)`) stays legal from any type, because the
/// parent-side checks govern the NEW parent. Setting the current parent
/// again (same canonical id) — or clearing an already-absent edge — is
/// a no-op: no history entry, no `updated_at` bump (the leaf guard is
/// categorical and applies before that no-op: an already-parentless
/// leaf still rejects the clear with the remedy). Any real change
/// mutates `issue.parent` and records
/// `parent: <old|none> -> <new|none> (reparent)` through the shared
/// history pipeline. `status` is untouched: a reparent is legal from
/// any state the other update flags are legal from.
///
/// # Errors
///
/// [`IssueError::Hierarchy`] when the parent is missing, is a leaf
/// type, is trashed, is the issue itself, or would close a cycle; when
/// the issue itself is a leaf type and the clear would remove its
/// required parent; [`IssueError::Parse`] when the vault type machine
/// is misconfigured; [`IssueError::Io`] / [`IssueError::Parse`] /
/// [`IssueError::Index`] when reading the parent or its chain fails.
pub fn set_parent_checked(
    vault: &crate::vault::Vault,
    issue: &mut Issue,
    parent: Option<&str>,
    now: &str,
) -> Result<(), IssueError> {
    let parent = parent.map(str::trim).filter(|id| !id.is_empty());
    if parent.is_none() {
        // Leaf types are child-only — removing
        // the parent edge would leave an invalid hierarchy (create
        // requires a parent for leaf types). The guard is categorical:
        // an already-parentless leaf (a pre-existing invalid state) is
        // also rejected with the remedy instead of no-opping. A type
        // absent from the vault's map is not known to be leaf-capable,
        // so the clear falls through.
        let machine = vault
            .type_machine()
            .map_err(|error| IssueError::Parse(format!("config error: {error}")))?;
        if machine
            .machine_for(&issue.r#type)
            .is_ok_and(|config| config.leaf)
        {
            return Err(IssueError::Hierarchy(format!(
                "cannot clear the parent of {}: leaf type '{}' is child-only — leaf-type issues require a parent; re-home with --parent <ID>",
                issue.id, issue.r#type
            )));
        }
    }
    // Canonicalize FIRST: the resolved id feeds every
    // check below, the no-op compare, the cycle walk, and the persisted
    // edge. Missing parents keep the seam's not-found wording; other
    // read failures surface as themselves (P3).
    let canonical = if let Some(raw) = parent {
        let parent_issue = resolve_parent(vault, raw).map_err(|error| match error {
            IssueError::NotFound(_) => {
                IssueError::Hierarchy(format!("parent issue not found: {raw}"))
            }
            other => other,
        })?;
        if parent_issue.id == issue.id {
            return Err(IssueError::Hierarchy(format!(
                "cannot reparent {}: an issue cannot be its own parent",
                issue.id
            )));
        }
        let machine = vault
            .type_machine()
            .map_err(|error| IssueError::Parse(format!("config error: {error}")))?;
        let parent_config = machine.machine_for(&parent_issue.r#type).map_err(|_| {
            IssueError::Hierarchy(format!(
                "cannot reparent: parent {} has no configured type",
                parent_issue.id
            ))
        })?;
        if parent_config.leaf {
            let mut allowed: Vec<&str> = machine
                .types
                .values()
                .filter(|config| !config.leaf)
                .map(|config| config.name.as_str())
                .collect();
            allowed.sort_unstable();
            return Err(IssueError::Hierarchy(format!(
                "cannot reparent: parent {} has leaf type '{}' (parent-capable types: {})",
                parent_issue.id,
                parent_issue.r#type,
                allowed.join(", ")
            )));
        }
        // Same-parent set is a no-op on CANONICAL ids: an alias
        // spelling of the stored edge records nothing.
        if parent_issue.id == issue.parent.as_deref().unwrap_or_default() {
            return Ok(());
        }
        // Cycle guard: walking the parent chain above the resolved
        // parent must never reach `issue`; each stored link is
        // resolved too, so alias forms already on disk cannot
        // defeat it. The path and the `seen` bound use canonical
        // ids; a dangling ancestor ends the walk (it cannot lead
        // back to `issue`).
        let canonical_id = parent_issue.id.clone();
        let mut cursor = parent_issue;
        let mut chain = vec![issue.id.clone(), cursor.id.clone()];
        let mut seen = vec![issue.id.clone(), cursor.id.clone()];
        while let Some(next_raw) = cursor.parent.clone() {
            let next = match resolve_parent(vault, &next_raw) {
                Ok(ancestor) => ancestor,
                Err(IssueError::NotFound(_)) => break,
                Err(error) => return Err(error),
            };
            chain.push(next.id.clone());
            if next.id == issue.id {
                return Err(IssueError::Hierarchy(format!(
                    "cannot reparent: cycle {}",
                    chain.join(" -> ")
                )));
            }
            if seen.contains(&next.id) {
                break;
            }
            seen.push(next.id.clone());
            cursor = next;
        }
        Some(canonical_id)
    } else {
        // Clearing an already-absent edge is a no-op.
        if issue.parent.is_none() {
            return Ok(());
        }
        None
    };
    let old = issue.parent.as_deref().unwrap_or("none").to_string();
    let new = canonical.as_deref().unwrap_or("none").to_string();
    issue.parent = canonical;
    issue.record_change(now, &format!("parent: {old} -> {new} (reparent)"));
    Ok(())
}

/// Retitle an issue and regenerate its filename slug: the slug is
/// derived from the new title with the create path's rules — `slugify`,
/// then the same uniqueness handling within the status directory (a
/// collision gets the `-2`, `-3`, … suffix; an empty derivation falls
/// back to the `<id>.md` filename, mirroring create). The writer then
/// moves the file to its canonical path and sweeps the old-slug copy.
/// `## History` records `title: A -> B`; the issue `id` — the identity —
/// is untouched, so no inbound-link rewrite is needed. A title that is
/// unchanged after trimming is a no-op (no history entry, no
/// `updated_at` bump). The parsed old title may legitimately carry line
/// breaks (a hand-written double-quoted scalar with `\n` escapes); its
/// breaks are escaped into the entry so it stays one physical `- ` line.
///
/// A slug pinned at create time (`slug` / `--slug`) is a create-time
/// affordance: a retitle replaces it with the regenerated slug. The
/// explicit-slug convention's loud collision error does not apply here —
/// the regenerated slug is title-derived, so it reuses the create path's
/// disambiguation and never silently takes another issue's file.
///
/// # Errors
///
/// [`IssueError::Parse`] when the new title is empty or whitespace;
/// [`IssueError::LineBreak`] when it carries a line break — the History
/// entry it renders would not parse; errors from the uniqueness scan
/// ([`IssueError::Io`], [`IssueError::Parse`]); a loud
/// [`IssueError::Parse`] when no collision-free slug is found after the
/// disambiguation bound.
pub(crate) fn set_title_checked(
    vault: &crate::vault::Vault,
    issue: &mut Issue,
    title: &str,
    now: &str,
) -> Result<(), IssueError> {
    let new_title = title.trim();
    if new_title.is_empty() {
        return Err(IssueError::Parse(
            "issue title must not be empty".to_string(),
        ));
    }
    crate::line_safety::validate_single_line("title", new_title)?;
    if new_title == issue.title {
        return Ok(());
    }
    let slug = crate::ids::slugify(new_title);
    let status_dir = issue_status_dir(vault, issue.project.as_deref(), issue.status);
    let mut final_slug = slug.clone();
    if !slug.is_empty() {
        const MAX_SLUG_DISAMBIGUATE: usize = 100;
        for counter in 1..=MAX_SLUG_DISAMBIGUATE {
            let check = crate::ids::check_slug_unique(&status_dir, &final_slug, &issue.id)?;
            if check.is_unique {
                break;
            }
            final_slug = format!("{slug}-{}", counter + 1);
        }
        let check = crate::ids::check_slug_unique(&status_dir, &final_slug, &issue.id)?;
        if !check.is_unique {
            return Err(IssueError::Parse(format!(
                "slug {final_slug:?} is already used by issue {} in {}",
                check.existing_id.as_deref().unwrap_or("?"),
                crate::graph::vault_relative_path(vault, &status_dir)
            )));
        }
    }
    let old_title = std::mem::replace(&mut issue.title, new_title.to_string());
    issue.slug = final_slug;
    let old_title = crate::line_safety::escape_line_breaks(&old_title);
    issue.record_change(now, &format!("title: {old_title} -> {new_title}"));
    Ok(())
}

/// Apply a retitle and write the issue as ONE critical section: the slug
/// scan and the write it binds to run under the `.nask/locks/`
/// path-keyed flock on the issue's post-transition status directory, so
/// two concurrent retitles — or a retitle and a create — into one status
/// directory cannot both claim the same slug suffix.
///
/// The caller composes the rest of its update on `issue` first and calls
/// this LAST, in place of `set_title_checked` + `write_issue_checked`:
/// the retitle must see the status directory the file lands in, and the
/// write must be the issue's single final write. Lock order (the only
/// order any path takes them): status directory → per-issue → archive.
/// Accepted deltas vs the former composition, combined calls only: the
/// `title: A -> B` History entry lands after the label/close entries;
/// argument-error precedence can flip; a close+retitle scans the final
/// status directory instead of the pre-close one.
///
/// # Errors
///
/// [`IssueError::Parse`] when the new title is empty or carries a line
/// break, or when no collision-free slug is found after the
/// disambiguation bound; [`IssueError::Precondition`] when
/// `expected_version` is empty or stale; [`IssueError::Io`] when the
/// lock or the write fails.
pub fn retitle_issue_checked(
    vault: &crate::vault::Vault,
    issue: &mut Issue,
    title: &str,
    now: &str,
    expected_version: &str,
) -> Result<PathBuf, IssueError> {
    let status_dir = issue_status_dir(vault, issue.project.as_deref(), issue.status);
    let _slug_lock = crate::edit_batch::lock_target_path(vault, &status_dir)?;
    set_title_checked(vault, issue, title, now)?;
    write_issue_checked(vault, issue, expected_version)
}

/// Place an issue into its post-transition status directory as ONE
/// critical section: under the path-keyed `.nask/locks/` flock on
/// `issue_status_dir(...)`, a slug suffix another issue already holds in
/// that directory is disambiguated with the create/retitle `-N` rule
/// (bound 100, loud `Parse` exhaustion), then the canonical checked
/// write runs inside the same section.
///
/// The caller composes the rest of its update on `issue` first and calls
/// this LAST, in place of [`write_issue_checked`], for updates WITHOUT a
/// retitle (`title = None`); with a retitle the caller uses
/// [`retitle_issue_checked`], which owns the same lock. Lock order (the
/// only order any path takes them): status directory → per-issue →
/// archive.
///
/// A disambiguation mutates `issue.slug` — hence the canonical filename,
/// from which the slug parses back — announces itself once on stderr,
/// and records NO History entry: the slug is a filename artefact,
/// exactly as on retitle. The resurrection paths
/// ([`restore_issue`] and archive hydration) keep their replay trade and
/// are NOT routed through this entry: they restore a recorded identity,
/// and a same-id collision there stays a loud `Exists`/`LiveFileExists`.
///
/// # Errors
///
/// As [`write_issue_checked`], plus [`IssueError::Parse`] when no
/// collision-free slug is found after the disambiguation bound, and
/// [`IssueError::Io`] when the directory lock cannot be taken.
pub fn write_issue_placed_checked(
    vault: &crate::vault::Vault,
    issue: &mut Issue,
    expected_version: &str,
) -> Result<PathBuf, IssueError> {
    let status_dir = issue_status_dir(vault, issue.project.as_deref(), issue.status);
    let _slug_lock = crate::edit_batch::lock_target_path(vault, &status_dir)?;
    resolve_destination_slug(vault, issue)?;
    write_issue_checked(vault, issue, expected_version)
}

/// Settle `issue.slug` against the destination status directory's slug
/// namespace: the create/retitle disambiguation loop — the first free
/// `-N` suffix within the bound of 100, exhaustion a loud
/// [`IssueError::Parse`]. A changed slug is announced once on stderr and
/// records no History entry. The caller MUST hold the destination
/// directory's flock (see [`write_issue_placed_checked`]); this helper
/// itself locks nothing.
fn resolve_destination_slug(
    vault: &crate::vault::Vault,
    issue: &mut Issue,
) -> Result<(), IssueError> {
    const MAX_SLUG_DISAMBIGUATE: usize = 100;
    let slug = issue.slug.clone();
    if slug.is_empty() {
        return Ok(());
    }
    let status_dir = issue_status_dir(vault, issue.project.as_deref(), issue.status);
    let mut final_slug = slug.clone();
    for counter in 1..=MAX_SLUG_DISAMBIGUATE {
        let check = crate::ids::check_slug_unique(&status_dir, &final_slug, &issue.id)?;
        if check.is_unique {
            break;
        }
        final_slug = format!("{slug}-{}", counter + 1);
    }
    let check = crate::ids::check_slug_unique(&status_dir, &final_slug, &issue.id)?;
    if !check.is_unique {
        return Err(IssueError::Parse(format!(
            "slug {final_slug:?} is already used by issue {} in {}",
            check.existing_id.as_deref().unwrap_or("?"),
            crate::graph::vault_relative_path(vault, &status_dir)
        )));
    }
    if final_slug != slug {
        eprintln!(
            "nask: {}: slug {slug:?} is taken in {}; moving as {final_slug:?}",
            issue.id,
            crate::graph::vault_relative_path(vault, &status_dir)
        );
        issue.slug = final_slug;
    }
    Ok(())
}

/// Ensure the per-status subdirectory skeleton exists under `issues/`,
/// scaffolding ONLY the vault machine's reachable statuses
/// ([`crate::workflow::StatusMachine::reachable_statuses`]): a simple
/// vault gets `open`/`in_progress`/`blocked`/
/// `deferred`/`closed`, the explicit FSM gets its ten, a free-form vault
/// (`status_fsm: false`) every status. Each created directory carries a
/// `.gitkeep` so empty status dirs stay trackable in git. Idempotent and
/// ADDITIVE — existing directories (including ones outside the reachable
/// set, e.g. from a full-FSM vault) are never pruned.
///
/// When `project` is `Some`, the layout is `issues/<project>/<status>/`.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors; [`IssueError::Parse`] when the
/// vault's status machine is malformed.
pub fn ensure_issue_layout(vault: &crate::vault::Vault) -> Result<(), IssueError> {
    ensure_issue_layout_for(vault, None)
}

/// Ensure the issue layout for an optional project subdirectory.
/// When `project` is `Some`, creates `issues/<project>/<status>/`
/// directories; otherwise `issues/<status>/`.
///
/// # Errors
///
/// [`IssueError::Io`] when any directory cannot be created;
/// [`IssueError::Parse`] when the vault's status machine is malformed.
pub fn ensure_issue_layout_for(
    vault: &crate::vault::Vault,
    project: Option<&str>,
) -> Result<(), IssueError> {
    ensure_issue_layout_reporting(vault, project).map(|_| ())
}

/// The `.gitkeep`-carrying layout creation that reports what it created —
/// the single implementation behind [`ensure_issue_layout_for`] and the
/// `doctor --fix` loud listing. Only the machine's
/// reachable status dirs are scaffolded (see
/// [`crate::workflow::StatusMachine::reachable_statuses`]); the returned
/// paths are the creations in scaffolding order (a new status dir, then
/// its `.gitkeep`), empty when the layout is already complete.
///
/// # Errors
///
/// Same as [`ensure_issue_layout_for`].
pub fn ensure_issue_layout_reporting(
    vault: &crate::vault::Vault,
    project: Option<&str>,
) -> Result<Vec<PathBuf>, IssueError> {
    let entries = missing_issue_layout_entries(vault, project)?;
    let mut created = Vec::new();
    for path in entries {
        if path
            .file_name()
            .is_some_and(|name| name == std::ffi::OsStr::new(".gitkeep"))
        {
            // Layout markers land atomically too.
            crate::edit_batch::write_atomic(&path, "")?;
        } else {
            fs::create_dir_all(&path)?;
        }
        created.push(path);
    }
    Ok(created)
}

/// The layout scaffolding entries [`ensure_issue_layout_reporting`] would
/// create for the vault machine's reachable statuses, in creation order
/// (a missing status dir, then its missing `.gitkeep`) — READ-ONLY. The
/// read-only planner behind the repair's `--dry-run` preview (planning
/// must never create the directories it reports).
///
/// # Errors
///
/// [`IssueError::Parse`] when the vault's status machine is malformed.
pub fn missing_issue_layout_entries(
    vault: &crate::vault::Vault,
    project: Option<&str>,
) -> Result<Vec<PathBuf>, IssueError> {
    let base = match project {
        Some(p) if !p.is_empty() => vault.issues_dir().join(p),
        _ => vault.issues_dir(),
    };
    let machine = vault
        .status_machine()
        .map_err(|error| IssueError::Parse(format!("config error: {error}")))?;
    let mut missing = Vec::new();
    for status in machine.reachable_statuses() {
        let dir = base.join(status_dir(status));
        if !dir.is_dir() {
            missing.push(dir.clone());
        }
        let keep = dir.join(".gitkeep");
        if !keep.exists() {
            missing.push(keep);
        }
    }
    Ok(missing)
}

/// The absolute directory for an issue's status when an optional project
/// is configured: `issues/<project>/<status>/` or `issues/<status>/`.
#[must_use]
pub fn issue_status_dir(
    vault: &crate::vault::Vault,
    project: Option<&str>,
    status: IssueStatus,
) -> PathBuf {
    match project {
        Some(p) if !p.is_empty() => vault.issues_dir().join(p).join(status_dir(status)),
        _ => vault.issues_dir().join(status_dir(status)),
    }
}

/// The subdirectory name an issue with `status` belongs in — the
/// `snake_case` status string (`open`, `in_progress`, `review`, ...).
#[must_use]
pub const fn status_dir(status: IssueStatus) -> &'static str {
    match status {
        IssueStatus::Open => "open",
        IssueStatus::InProgress => "in_progress",
        IssueStatus::Review => "review",
        IssueStatus::NeedsChanges => "needs_changes",
        IssueStatus::Fix => "fix",
        IssueStatus::ReReview => "re_review",
        IssueStatus::Integrate => "integrate",
        IssueStatus::Blocked => "blocked",
        IssueStatus::Deferred => "deferred",
        IssueStatus::Closed => "closed",
    }
}

/// The canonical on-disk path for an issue with `status`:
/// `issues/<status>/<ID>-<slug>.md`. When `slug` is empty,
/// falls back to `issues/<status>/<ID>.md` for backward compatibility.
/// When `project` is `Some`, the path is
/// `issues/<project>/<status>/<ID>-<slug>.md` (per-project).
#[must_use]
pub fn issue_path_for(
    vault: &crate::vault::Vault,
    project: Option<&str>,
    status: IssueStatus,
    id: &str,
    slug: &str,
) -> PathBuf {
    let filename = crate::ids::issue_filename(id, slug);
    issue_status_dir(vault, project, status).join(filename)
}

/// Legacy path helper — calls [`issue_path_for`] with no project and an
/// empty slug. Prefer [`issue_path_for`] when the issue's project and
/// slug are known.
#[must_use]
pub fn issue_path_legacy(vault: &crate::vault::Vault, status: IssueStatus, id: &str) -> PathBuf {
    issue_path_for(vault, None, status, id, "")
}

/// Whether an issue file stem addresses `id`: the stem is the id itself
/// (a legacy `<ID>.md`) or `{id}-{slug}`. This is the relation
/// [`find_issue_path`] implements — exact stem first, then the id prefix —
/// so a file outside both forms answers to no id lookup at all.
#[must_use]
pub(crate) fn stem_addresses_id(stem: &str, id: &str) -> bool {
    stem == id || stem.starts_with(&format!("{id}-"))
}

/// Find the on-disk path of an issue by id (or file stem), searching every
/// status subdirectory. Trashed files (`issues/.trash/`) and archive
/// records (`issues/.archive/`) are excluded — archived issues have no
/// markdown file and resolve via [`crate::archive::read_archived`].
///
/// Matching: first tries exact stem match (`<ID>` for legacy
/// files), then prefix match (`<ID>-<slug>` for slug-based filenames).
/// When multiple files share the same ID prefix (stale copies), the first
/// match wins.
///
/// # Errors
///
/// [`IssueError::NotFound`] when no issue file matches; [`IssueError::Io`]
/// on filesystem errors.
pub fn find_issue_path(
    vault: &crate::vault::Vault,
    id_or_stem: &str,
) -> Result<PathBuf, IssueError> {
    let id = normalize_id(id_or_stem);
    let files = crate::index::markdown_files(vault, &vault.issues_dir())?;
    // First try exact stem match (legacy <ID>.md)
    if let Some(path) = files.iter().find(|path| {
        path.file_stem()
            .and_then(OsStr::to_str)
            .is_some_and(|stem| stem == id)
    }) {
        return Ok(path.clone());
    }
    // Then try prefix match (<ID>-<slug>.md)
    let prefix = format!("{id}-");
    if let Some(path) = files.iter().find(|path| {
        path.file_stem()
            .and_then(OsStr::to_str)
            .is_some_and(|stem| stem.starts_with(&prefix))
    }) {
        return Ok(path.clone());
    }
    Err(IssueError::NotFound(id_or_stem.to_string()))
}

/// Normalize a user-supplied id: strip a trailing `.md` and any directory
/// prefix, so `issues/open/<id>.md` and `<id>` both resolve.
fn normalize_id(id_or_stem: &str) -> &str {
    id_or_stem
        .trim_end_matches(".md")
        .split('/')
        .next_back()
        .unwrap_or(id_or_stem)
}

/// Validate a caller-supplied version token against the rendered
/// markdown of an [`Issue`] (parity with
/// [`crate::doc::validate_version`]), through the ONE policy seam
/// ([`crate::mutation::check`]).
///
/// An empty token is the typed `precondition_required` class
/// ([`IssueError::Precondition`]); a wrong token is `precondition_failed`
/// carrying both the caller's and the current tokens so the caller can
/// re-read and retry.
///
/// # Errors
///
/// [`IssueError::Precondition`] with the typed class when the token is
/// absent or does not match the current rendered issue.
pub fn validate_issue_version(issue: &Issue, expected_version: &str) -> Result<(), IssueError> {
    crate::mutation::check(&issue.version(), Some(expected_version), &issue.id)
        .map_err(IssueError::from)
}

/// The seam check over an issue's dual-token contract: the
/// canonical render token ([`Issue::version`]) first, then the raw-bytes
/// token of the live markdown file when one exists. Returns the typed
/// [`crate::mutation::PreconditionError`] when neither matches (the
/// failure names the canonical token — the read channel's token — and
/// the entity id as the recovery target).
///
/// The dual acceptance exists because the two read channels emit
/// different tokens for the same content: `Issue::version()` hashes the
/// canonical re-render, while the unified numbered read (`nask read` /
/// `issue read`) hashes the RAW on-disk bytes — the token the `edit`
/// seam validates against. A hand-written or foreign-formatted file has
/// bytes that differ from its canonical render, so accepting only one of
/// the two tokens stonewalls every update of such a file (the dual-check
/// defect). A concurrent change to the file changes both, so the
/// compare-and-swap guarantee is preserved; a formatting-only concurrent
/// change changes only the raw token. Archived issues have no markdown
/// file: only the canonical token (the archive record's fold) validates.
pub(crate) fn check_dual_token(
    canonical: Option<&str>,
    disk_text: Option<&str>,
    expected: &str,
    target: &str,
) -> Result<(), crate::mutation::PreconditionError> {
    let raw = disk_text.map(crate::edit_batch::version_for);
    let mut failure: Option<crate::mutation::PreconditionError> = None;
    for current in canonical.into_iter().chain(raw.as_deref()) {
        match crate::mutation::check(current, Some(expected), target) {
            Ok(()) => return Ok(()),
            Err(error @ crate::mutation::PreconditionError::Required { .. }) => return Err(error),
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    Err(failure.unwrap_or_else(|| crate::mutation::PreconditionError::required(target)))
}

/// The live-file form of [`check_dual_token`]: reads the issue's current
/// markdown text from disk (when one exists) and runs the dual check.
pub(crate) fn check_issue_version_on_disk(
    vault: &crate::vault::Vault,
    issue: &Issue,
    expected_version: &str,
) -> Result<(), crate::mutation::PreconditionError> {
    let disk_text = find_issue_path(vault, &issue.id)
        .ok()
        .and_then(|path| fs::read_to_string(path).ok());
    check_dual_token(
        Some(&issue.version()),
        disk_text.as_deref(),
        expected_version,
        &issue.id,
    )
}

/// Validate a caller-supplied version token against an issue AND the raw
/// bytes of its live markdown file when one exists — the
/// public form of `check_issue_version_on_disk`.
///
/// # Errors
///
/// [`IssueError::Precondition`] with the typed `precondition_required`
/// class when `expected_version` is empty, or the `precondition_failed`
/// class when the token matches neither the canonical render nor the
/// live file's raw bytes (the error names the canonical current token).
pub fn validate_issue_version_on_disk(
    vault: &crate::vault::Vault,
    issue: &Issue,
    expected_version: &str,
) -> Result<(), IssueError> {
    check_issue_version_on_disk(vault, issue, expected_version).map_err(IssueError::from)
}

/// Write an issue to its canonical location only when its current bytes
/// match a caller version token (parity with
/// [`crate::doc::write_doc_body_checked`]).
///
/// The version is checked twice: once against the just-read on-disk
/// snapshot (so a stale caller token fails before the file is opened
/// for writing), and again inside `write_issue_inner` under the
/// per-issue lock against the lock-held re-read of the same path (so a
/// concurrent writer that lands between the outer validation and the
/// inner write cannot produce a lost update). The inner write uses
/// `crate::edit_batch::write_atomic` (the issue writer's existing
/// atomic path), not the doc text-checked writer, because the issue
/// layout moves files between status subdirs — the doc text-checked
/// writer resolves via `read_doc` and would not see a status move the
/// caller triggered.
///
/// Both checks accept either of the two tokens that identify the
/// current content: the canonical render token
/// ([`Issue::version`]) and the raw-bytes token the unified numbered
/// read emits ([`crate::edit_batch::version_for`] over the file text).
/// A hand-written file whose bytes differ from its canonical render
/// therefore updates normally; the write canonicalizes the file (loudly
/// when the raw token matched).
///
/// An empty caller token is the typed `precondition_required` class
/// ([`IssueError::Precondition`]) before any read; a stale token is the
/// `precondition_failed` class before any byte on disk is touched.
///
/// The target's filename stem settles against the live file under the
/// same per-issue lock: the carried `slug` is path-derived state, so a
/// rename that landed after the caller's read (the slug migration) keeps
/// its migrated `<id>-<slug>` stem instead of having the write re-create
/// the legacy `<id>.md` path and sweep the migrated file. The directory
/// still follows the issue's `status` and `project`.
///
/// # Errors
///
/// [`IssueError::Precondition`] with the typed class when
/// `expected_version` is empty or matches neither the current rendered
/// issue nor the current file's raw bytes; [`IssueError::Io`] /
/// [`IssueError::Parse`] on filesystem / archive config failures.
pub fn write_issue_checked(
    vault: &crate::vault::Vault,
    issue: &Issue,
    expected_version: &str,
) -> Result<PathBuf, IssueError> {
    write_issue_checked_inner(vault, issue, expected_version, true)
}

/// Write an issue to its canonical location only when its current bytes
/// match a caller version token, while the caller ALREADY holds the
/// per-issue lock. Every check of [`write_issue_checked`] runs; the only
/// difference is the nested per-issue acquisition, which is skipped — a
/// second `flock` on the already-held key from this process blocks
/// forever.
///
/// A caller reaches this writer only when its own key pass acquired
/// `issue:<id>` and holds it across the checks and the write, so the
/// preflight and the write bind to one critical section: a concurrent
/// issue mutation that requests this key cannot land between them.
///
/// # Errors
///
/// Same as [`write_issue_checked`].
pub(crate) fn write_issue_checked_lockheld(
    vault: &crate::vault::Vault,
    issue: &Issue,
    expected_version: &str,
) -> Result<PathBuf, IssueError> {
    write_issue_checked_inner(vault, issue, expected_version, false)
}

/// The shared body of [`write_issue_checked`] and
/// [`write_issue_checked_lockheld`]. `lock` gates the per-issue lock
/// acquisition inside `write_issue_inner`; it is `true` when this body
/// owns the key and `false` when the caller's key pass already holds it.
fn write_issue_checked_inner(
    vault: &crate::vault::Vault,
    issue: &Issue,
    expected_version: &str,
    lock: bool,
) -> Result<PathBuf, IssueError> {
    if expected_version.is_empty() {
        return Err(IssueError::Precondition(
            crate::mutation::PreconditionError::required(&issue.id),
        ));
    }
    // Outer preflight: read the issue the caller is editing and check
    // the version against the rendered snapshot (AND the raw on-disk
    // bytes — the unified read's token) through the seam's
    // dual check. A stale token fails here without touching the file. A
    // raw-bytes match means the file's bytes differ from the canonical
    // render (a hand edit): the write canonicalizes the file, announced
    // once here (loud).
    let current = read_issue(vault, &issue.id)?;
    check_issue_version_on_disk(vault, &current, expected_version).map_err(IssueError::from)?;
    if current.version() != expected_version {
        // The dual check passed, so the raw-bytes token matched.
        eprintln!(
            "nask: {}: the file's bytes differ from the canonical render; the \
             raw-bytes version token matched — writing the canonical form",
            issue.id
        );
    }
    // Inner write under the per-issue lock. write_issue_inner acquires
    // the lock itself (lock=true) so the canonical target path and the
    // file bytes are validated as one critical section. The same
    // `expected_version` is threaded into the inner writer so the
    // lock-held re-read and the outer preflight bind to the same file
    // (no internal fresh-version substitution). A caller that already
    // holds the key passes `lock=false`.
    write_issue_inner(vault, issue, true, lock, Some(expected_version))
}

/// Write an issue to its canonical location `issues/<status>/<id>.md`,
/// creating the directory as needed and removing a stale copy from another
/// status directory (status moves are file moves, so state is visible in
/// `git status`). Returns the written path.
///
/// The filename's stem settles against the live file under the per-issue
/// lock: a file renamed since the caller read it (the slug migration)
/// keeps its migrated `<id>-<slug>` stem, while the directory follows the
/// issue's `status` and `project` — a rename is not a status change.
///
/// When the issue's status is a configured archive status (default:
/// closed, from `archive.archive_statuses`), the markdown file is then
/// archived away: the record is appended to
/// `issues/.archive/closed.jsonl` and the file removed, so a close is a
/// one-line git diff. Nothing else is touched: no issue leaves the
/// working tree for a size or age reason.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors; [`IssueError::Parse`] when
/// the vault's `archive:` config is malformed.
pub fn write_issue(vault: &crate::vault::Vault, issue: &Issue) -> Result<PathBuf, IssueError> {
    // The unversioned canonical writer is not a resurrection
    // path — `write_issue_locked` (restore) is the one sanctioned
    // exception, and it deliberately bypasses this wrapper.
    refuse_trashed_write(vault, &issue.id)?;
    write_issue_inner(vault, issue, true, true, None)
}

/// Write an issue to its canonical location while the caller ALREADY holds
/// the per-issue lock (restore's complete-RMW, mirroring the
/// lock-held [`materialize_issue_locked`] seam). Identical to
/// [`write_issue`] (archive-status records re-compact away) except the
/// nested per-issue lock acquisition is skipped, so the caller can span
/// ONE lock across the whole read → Exists → resurrect → prune cycle; a
/// nested acquire on the already-held flock would deadlock.
///
/// # Errors
///
/// Same as [`write_issue`].
pub(crate) fn write_issue_locked(
    vault: &crate::vault::Vault,
    issue: &Issue,
) -> Result<PathBuf, IssueError> {
    write_issue_inner(vault, issue, true, false, None)
}

/// Materialize an archived issue to markdown while the caller already
/// holds the per-issue lock (the batch editor's archived body-edit path
/// — the lock is acquired once for the whole critical section, so a
/// nested acquire would deadlock). Same hydration policy as
/// [`materialize_issue`]: only statuses in `archive.hydrate_statuses`
/// may materialize; the file is written atomically and no compaction
/// runs (the archive record stays, shadowed by markdown).
///
/// # Errors
///
/// Same as [`materialize_issue`].
pub fn materialize_issue_locked(
    vault: &crate::vault::Vault,
    issue: &Issue,
) -> Result<PathBuf, IssueError> {
    // A trashed record is never materialized — the body-edit
    // hydration arm must not resurrect a deleted issue.
    refuse_trashed_write(vault, &issue.id)?;
    let config = vault.archive_config()?;
    if !config.hydrate_statuses.contains(&issue.status) {
        let allowed = config
            .hydrate_statuses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(IssueError::Hydration(format!(
            "status {0} is not in archive.hydrate_statuses ([{allowed}])",
            issue.status
        )));
    }
    write_issue_inner(vault, issue, false, false, None)
}

/// Materialize an issue to markdown WITHOUT compacting it away — the
/// hybrid-hydration write path. Writes
/// `issues/<status>/<id>.md` and removes stale copies from other status
/// directories, but skips the archive compaction, so the file stays on
/// disk. Used to hydrate an archived issue before an edit: an edited
/// issue is by definition active again (it has a file), so the archive
/// record is shadowed, not removed (markdown wins on read).
///
/// The hydration policy is config-driven: only statuses in
/// `archive.hydrate_statuses` (default: every status the machine can
/// hold) may materialize.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors; [`IssueError::Hydration`]
/// when the issue's status is not in `archive.hydrate_statuses`;
/// [`IssueError::Parse`] when the vault's `archive:` config is
/// malformed.
pub fn materialize_issue(
    vault: &crate::vault::Vault,
    issue: &Issue,
) -> Result<PathBuf, IssueError> {
    // Never resurrect a trashed issue (the CLI editor path
    // hydrates through here).
    refuse_trashed_write(vault, &issue.id)?;
    let config = vault.archive_config()?;
    if !config.hydrate_statuses.contains(&issue.status) {
        let allowed = config
            .hydrate_statuses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(IssueError::Hydration(format!(
            "status {0} is not in archive.hydrate_statuses ([{allowed}])",
            issue.status
        )));
    }
    write_issue_inner(vault, issue, false, true, None)
}

/// Materialize an archived issue to markdown with the
/// `archive.hydrate_statuses` policy applied by the CALLER (the operator
/// hydrate verb applies it once for the whole batch, with its explicit
/// `--force` override). Identical write semantics to
/// [`materialize_issue_locked`] — no compaction runs, the record stays
/// shadowed by the markdown — and, like every materialization seam, a
/// trashed id is refused.
///
/// The caller MUST hold the per-issue lock (the lock-held sibling of
/// [`materialize_issue`], so the operator verb's collision re-check and
/// its markdown write stay one critical section).
///
/// # Errors
///
/// [`IssueError::Trashed`] for a deleted id; [`IssueError::Io`] /
/// [`IssueError::Parse`] on write and render-validation failures.
pub fn materialize_issue_prechecked(
    vault: &crate::vault::Vault,
    issue: &Issue,
) -> Result<PathBuf, IssueError> {
    refuse_trashed_write(vault, &issue.id)?;
    write_issue_inner(vault, issue, false, false, None)
}

/// Refuse a write whose target id is trashed. Deletion is
/// terminal for versioned writes and edit-path materializations; token
/// equality cannot discriminate the intent (a delete preserves the fold,
/// so the pre-delete token equals the trash record's version), so the
/// RECORD CLASS is the discriminator. The sanctioned reversal is
/// `restore` (versionless), which rehydrates the record and prunes
/// it; subsequent writes then bind the live file.
fn refuse_trashed_write(vault: &crate::vault::Vault, id: &str) -> Result<(), IssueError> {
    if crate::archive::read_trashed(vault, id)?.is_some() {
        return Err(IssueError::Trashed { id: id.to_string() });
    }
    Ok(())
}

/// When no live markdown exists but an archive (or trash)
/// record does, the record's fold is the only current content the
/// caller's token can validly bind to. A token that bound to the
/// pre-close markdown — a concurrent CLOSE (compaction removes the
/// file) landed between the unlocked outer preflight and the lock-held
/// write — is the stale precondition class, never a silent shadow of the archival. A
/// genuinely archived materialization carries the fold token and
/// proceeds; an id with no record at all stays lenient (pure
/// materialization). TRASH records never reach this comparison: the
/// versioned arm refuses them outright first.
fn require_archived_fold_version(
    vault: &crate::vault::Vault,
    id: &str,
    expected: &str,
) -> Result<(), IssueError> {
    if let Some(archived) = crate::archive::read_archived(vault, id)? {
        crate::mutation::check(&archived.version(), Some(expected), id)
            .map_err(IssueError::from)?;
    }
    Ok(())
}

/// The slug the write must target, settled against the live file under
/// the per-issue hold.
///
/// `issue.slug` is path-derived state — [`parse_issue`] strips `{id}-`
/// from the stem and [`render_issue`] never emits it — so it belongs to
/// the file the caller read, and a rename leaves the bytes (and
/// therefore the caller's version token) unchanged. Deriving the target
/// from the carried slug alone lets a caller that parsed the legacy
/// `<id>.md` stem undo the slug migration: the write lands at the legacy
/// path and the stale-copy sweep then removes the migrated file.
///
/// An EMPTY carried slug over a slugged live stem is that stale shape:
/// the migration renamed the file after the caller's read. The caller is
/// not the retitle seam's deliberate un-slug, because that seam pairs an
/// empty derived slug with a changed title. The live stem is then
/// authoritative, while the caller's status and project still decide the
/// directory — a rename is not a status change. A NON-EMPTY carried slug
/// is never overridden: the retitle and placement seams set it
/// immediately before the write, so it is the caller's slug decision.
fn settled_write_slug(vault: &crate::vault::Vault, issue: &Issue) -> Result<String, IssueError> {
    let live_path = match find_issue_path(vault, &issue.id) {
        Ok(path) => path,
        Err(IssueError::NotFound(_)) => return Ok(issue.slug.clone()),
        Err(error) => return Err(error),
    };
    let live_slug = live_path
        .file_stem()
        .and_then(OsStr::to_str)
        .and_then(|stem| stem.strip_prefix(&format!("{}-", issue.id)))
        .unwrap_or_default();
    if live_slug == issue.slug.as_str() || !issue.slug.is_empty() || live_slug.is_empty() {
        return Ok(issue.slug.clone());
    }
    // A title that derives no slug and has changed since the live file
    // was written is the retitle seam's explicit un-slug, not a stale
    // parse: keep the caller's (empty) stem. An unparseable live file
    // cannot be the retitle seam's source — that seam reads before it
    // writes — so the live stem wins there.
    let retitle_clears_the_slug = crate::ids::slugify(&issue.title).is_empty()
        && fs::read_to_string(&live_path)
            .ok()
            .and_then(|text| {
                parse_issue(&crate::graph::vault_relative_path(vault, &live_path), &text).ok()
            })
            .is_some_and(|live| live.title != issue.title);
    if retitle_clears_the_slug {
        return Ok(issue.slug.clone());
    }
    Ok(live_slug.to_string())
}

/// The shared writer: write the markdown file, sweep stale copies, and —
/// when `compact` is set — archive the issue away if its status is a
/// compact status. `lock` gates
/// the per-issue lock acquisition: the batch editor holds it for its
/// whole critical section and passes `false`. `expected_version`, when
/// `Some`, re-validates the on-disk rendered markdown against the
/// caller-supplied token under the per-issue lock — a concurrent writer
/// that lands between the outer validation and this write produces
/// [`IssueError::Precondition`] with the current token. `None` skips the
/// re-validation (legacy callers that do not yet thread a version).
///
/// The target's stem is settled against the live file under the hold
/// ([`settled_write_slug`]): the carried slug is path-derived state, so a
/// migration rename that landed after the caller's read must not make
/// the writer re-create the legacy stem and sweep the migrated file.
fn write_issue_inner(
    vault: &crate::vault::Vault,
    issue: &Issue,
    compact: bool,
    lock: bool,
    expected_version: Option<&str>,
) -> Result<PathBuf, IssueError> {
    // Resolve the archive policy BEFORE any byte is written. A fatal
    // archive config (a retired key, a malformed block) must refuse the
    // mutation outright: writing first and loading after would leave the
    // change on disk while reporting failure, and a refused close would
    // leave a closed markdown file with no archive record. The one load is
    // threaded down to the compaction step, so the whole write runs
    // against one policy.
    let archive_config = if compact {
        Some(vault.archive_config()?)
    } else {
        None
    };
    let text = render_issue(issue);
    let _lock = if lock {
        Some(crate::edit_batch::lock_issue(vault, &issue.id)?)
    } else {
        None
    };
    // The target is computed UNDER the hold, from the stem the live file
    // carries — never from the pre-lock `issue.slug`, which a rename can
    // stale (see [`settled_write_slug`]). The status directory still
    // follows the caller's `status`/`project`; only the stem settles.
    let target = issue_path_for(
        vault,
        issue.project.as_deref(),
        issue.status,
        &issue.id,
        &settled_write_slug(vault, issue)?,
    );
    crate::parse::refuse_unparseable_render(
        &issue.id,
        parse_issue(&crate::graph::vault_relative_path(vault, &target), &text).err(),
    )
    .map_err(|error| IssueError::Parse(error.to_string()))?;
    fs::create_dir_all(
        target
            .parent()
            .ok_or_else(|| IssueError::Io(std::io::Error::other("issue path has no parent")))?,
    )?;
    // Inner version check: under the per-issue lock, re-validate the
    // caller's token against the CURRENT on-disk markdown. A concurrent
    // write that landed between the outer preflight and this critical
    // section is loud here (the outer read and the inner write bind to
    // the same file via the per-issue lock + the lock-held re-read).
    //
    // The re-read resolves the CURRENT path
    // (`find_issue_path`), never the `target` derived from the issue's
    // NEW status. On a status move `target` is the new-status path and
    // does not exist yet, so reading it took the `md_missing` arm and
    // skipped the re-check entirely — a write that landed between the
    // unlocked outer preflight and the lock was silently lost (the
    // stale-copy sweep then removed the surviving file). `md_missing`
    // now means "no live file at all" (the genuinely archived
    // materialization arm); the outer preflight resolves through the
    // same finder, so the token binding is single-sourced.
    //
    // A missing file is the materialization signal (the issue is
    // archived and the caller is bringing it back to markdown): the
    // caller's expected token was computed against the issue's rendered
    // markdown, not against a file, so the absence of a file is not a
    // stale token — it is the canonical path the writer then takes. In
    // that archived case the token actually bound to the ARCHIVE
    // record's fold, so when the materialization re-compacts
    // the version must be revalidated UNDER the archive flock —
    // otherwise a concurrent archive mutation would be silently
    // clobbered.
    //
    // The lock-held re-read accepts EITHER token — the
    // canonical render or the raw on-disk bytes — so the two read
    // channels (`Issue::version()` and the unified numbered read) agree
    // with the writer. The raw-bytes/canonicalization announcement is
    // emitted once by the caller (write_issue_checked's outer preflight).
    let mut md_missing = false;
    if let Some(expected) = expected_version {
        // A TRASH record is terminal for versioned writes.
        // The delete preserves the fold, so the pre-delete token equals
        // the trash record's version — token equality cannot tell a write
        // from a delete; the record class must. Refuse outright (no
        // materialization arm); `restore` is the sanctioned reversal.
        refuse_trashed_write(vault, &issue.id)?;
        match find_issue_path(vault, &issue.id) {
            Ok(current_path) => match fs::read_to_string(&current_path) {
                Ok(current_text) => {
                    let parsed = parse_issue(
                        &crate::graph::vault_relative_path(vault, &current_path),
                        &current_text,
                    )
                    .ok();
                    let canonical_token = parsed.as_ref().map(Issue::version);
                    // The lock-held re-check is the guard form of the one
                    // check, over the dual-token contract.
                    check_dual_token(
                        canonical_token.as_deref(),
                        Some(&current_text),
                        expected,
                        &issue.id,
                    )
                    .map_err(IssueError::from)?;
                }
                // The file vanished between the resolve and the read (a
                // concurrent sweep): the archived arm.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    require_archived_fold_version(vault, &issue.id, expected)?;
                    md_missing = true;
                }
                Err(error) => return Err(IssueError::Io(error)),
            },
            Err(IssueError::NotFound(_)) => {
                // A concurrent CLOSE may have archived the
                // issue between the outer preflight and this lock; the
                // stale markdown token must not shadow it.
                require_archived_fold_version(vault, &issue.id, expected)?;
                md_missing = true;
            }
            Err(error) => return Err(error),
        }
    }
    crate::edit_batch::write_atomic(&target, &text)?;
    // Remove every stale copy in other status directories. For slug-based
    // filenames, match by ID prefix (the stem starts with the id); for
    // legacy files, match by exact stem.
    for path in crate::index::markdown_files(vault, &vault.issues_dir())? {
        if path != target
            && path
                .file_stem()
                .and_then(OsStr::to_str)
                .is_some_and(|stem| stem_addresses_id(stem, &issue.id))
        {
            fs::remove_file(path)?;
        }
    }
    if let Some(config) = &archive_config
        && config.archive_statuses.contains(&issue.status)
    {
        // Both compactions remove `target` — the path written above — never
        // a path re-derived from the carried slug: the settlement may have
        // retargeted the write, and a carried-slug removal would take the
        // `NotFound` arm and leave the closed markdown live beside the
        // record.
        //
        // When the caller's token bound to the ARCHIVE fold
        // (materialization — no markdown file existed) and a token was
        // supplied, the re-compaction revalidates the version UNDER the
        // archive flock so a concurrent archive mutation in the
        // read-to-append window is a loud StaleVersion, never a silent
        // lost update. Live closes (which validated against the markdown
        // file under the per-issue lock) keep the fast path.
        if md_missing {
            if let Some(expected) = expected_version {
                if let Err(error) =
                    crate::archive::compact_on_close_checked(vault, issue, expected, &target)
                {
                    // Abort-residue cleanup. A loud stale
                    // precondition from the checked re-compaction means
                    // the materialization LOST the archive race — the
                    // markdown written above carries a divergent lineage
                    // (the fold, not this file, is authoritative). Left on
                    // disk it resurfaces as a live issue (live-first
                    // resolver + md-first read), and a later md-lineage
                    // mutation re-snapshots it through the UNCHECKED
                    // `compact_on_close` fast path, whose fold reset
                    // silently drops the concurrent record that won.
                    // The cleanup is best-effort — the abort's
                    // error class (the stale precondition) must survive even when
                    // removing the divergent materialization fails with a
                    // non-NotFound fs error (a caller branching on
                    // precondition must keep its retry semantics, not see
                    // a misleading Io). On failure the orphan is warned to
                    // stderr and re-swept by the stale-copy scan of the
                    // next per-issue write or doctor's layout
                    // normalization; the abort error always propagates
                    // unchanged.
                    if let Err(cleanup) = fs::remove_file(&target)
                        && cleanup.kind() != std::io::ErrorKind::NotFound
                    {
                        eprintln!(
                            "nask: abort-residue cleanup failed to remove {}: {cleanup} \
                                 (divergent materialization left on disk; re-swept by the \
                                 next write)",
                            crate::graph::vault_relative_path(vault, &target)
                        );
                    }
                    return Err(error.into());
                }
            } else {
                crate::archive::compact_on_close(vault, issue, &target)?;
            }
        } else {
            crate::archive::compact_on_close(vault, issue, &target)?;
        }
    }
    Ok(target)
}

/// The register belt the issue delete surfaces share: refuse a reference
/// that names a register entry, because the entry owns the file's identity
/// and the trash cannot carry it.
///
/// Membership is decided on the family the delete acts on: `delete_issue`
/// normalises the reference to an issue id and acts under `issues/`, so the
/// belt asks [`crate::target::resolve_issue`]. The kind-agnostic resolution
/// would answer a vault-root register file first for a `./<id>.md`
/// spelling and shadow the issue the operation would trash.
///
/// The raw-key fallback fires only where the issue resolver errs, so it
/// cannot deny a delete the operation could complete: a resolved issue is
/// never a register entry — the register refuses a key inside a content
/// root, so an entry under `issues/` is configuration that never opens —
/// and a reference the issue family cannot place leaves the operation
/// nothing to trash.
///
/// An ambiguous reference is not a register refusal: the resolver names
/// every candidate and the paths that address each, and that answer is the
/// caller's escape. The raw-key fallback answers a miss, never a loud
/// error.
fn refuse_registered(
    vault: &crate::vault::Vault,
    operation: &'static str,
    input: &str,
) -> Result<(), IssueError> {
    let names_register = match crate::target::resolve_issue(vault, input) {
        Ok(target) => target.protection_context(vault).is_registered(),
        Err(error @ crate::target::TargetError::Ambiguous { .. }) => {
            return Err(error.into());
        }
        Err(_) => crate::target::registered_reference(vault, input),
    };
    if names_register {
        return Err(IssueError::Registered {
            operation,
            path: input.to_string(),
        });
    }
    Ok(())
}

/// Soft-delete an issue: append it to `issues/.archive/trash.jsonl` and
/// remove the markdown file (trash compacts — it is not git-tracked, so
/// the archive line is the only record). Archived closed
/// issues delete the same way (append to trash, nothing to remove).
/// Returns the trash archive path. Deleting an already-trashed record is
/// [`IssueError::NotFound`] (trash records are terminal; re-deleting is a
/// no-op and stays an error).
///
/// The tokenless building block: the CLI surface requires the
/// version-checked [`delete_issue_checked`]. This path takes no lock at all,
/// so it excludes no concurrent writer — a caller that needs the exclusion
/// uses the checked form, which holds the per-issue key.
///
/// # Errors
///
/// [`IssueError::Registered`] when the reference names a `managed_paths:`
/// register entry; [`IssueError::NotFound`] when nothing matches;
/// [`IssueError::Io`] on filesystem errors.
pub fn delete_issue(vault: &crate::vault::Vault, id_or_stem: &str) -> Result<PathBuf, IssueError> {
    refuse_registered(vault, "delete", id_or_stem)?;
    let id = normalize_id(id_or_stem);
    let issue = match find_issue_path(vault, id) {
        Ok(path) => {
            let text = fs::read_to_string(&path)?;
            let parsed = parse_issue(&crate::graph::vault_relative_path(vault, &path), &text)?;
            fs::remove_file(&path)?;
            parsed
        }
        Err(_) => {
            // The archived delete is a COMPLETE RMW — under the
            // closed-archive flock the freshest effective record is re-read
            // and trashed, so a concurrent closed-log write can never be
            // shadowed by a stale trash line.
            return crate::archive::trash_archived(vault, id, None).map_err(IssueError::from);
        }
    };
    crate::archive::compact_to_trash(vault, &issue)?;
    Ok(crate::archive::trash_archive_path_for(
        vault,
        issue.project.as_deref(),
    ))
}

/// Version-checked soft-delete: the caller MUST
/// supply the target issue's current version token. Under the per-issue
/// cross-process lock the on-disk file is re-read and its token
/// re-validated through the dual-token contract — the canonical render
/// token or the raw-bytes token the unified numbered read serves — so
/// the token from any read surface deletes the file and a concurrent
/// write between the token being served and this delete lands as a loud
/// [`IssueError::Precondition`] instead of a silently-trashed newer
/// state. Archived issues (no markdown file) validate the token against
/// the hydrated archive record before trashing.
///
/// The per-issue key is the frontmatter `id` of the resolved file, never
/// the caller's spelling: [`find_issue_path`] also resolves a full
/// `<ID>-<slug>` stem, which names no key any writer takes. The id is read
/// from the file's bytes, its key acquired, and the file re-read under that
/// key; a changed id refuses loudly ([`IssueError::IdentityChanged`]).
///
/// # Errors
///
/// [`IssueError::Registered`] when the reference names a `managed_paths:`
/// register entry (decided before the token gate);
/// [`IssueError::Precondition`] on an absent token (the typed
/// `precondition_required` class) or when the token does not match the
/// current state; [`IssueError::NotFound`] when nothing matches;
/// [`IssueError::Io`] on filesystem errors.
pub fn delete_issue_checked(
    vault: &crate::vault::Vault,
    id_or_stem: &str,
    expected_version: &str,
) -> Result<PathBuf, IssueError> {
    refuse_registered(vault, "delete", id_or_stem)?;
    if expected_version.is_empty() {
        return Err(IssueError::Precondition(
            crate::mutation::PreconditionError::required(id_or_stem),
        ));
    }
    let id = normalize_id(id_or_stem);
    let Ok(path) = find_issue_path(vault, id) else {
        // Archived: the token binds to the archive fold — the
        // delete is a COMPLETE RMW: the closed-archive flock spans
        // read → version revalidate → trash append, so a concurrent
        // closed-log write is never shadowed by a stale trash line.
        return crate::archive::trash_archived(vault, id, Some(expected_version))
            .map_err(IssueError::from);
    };
    // The per-issue key is the frontmatter id of the bytes, never the
    // caller's spelling: `find_issue_path` also resolves a full
    // `<ID>-<slug>` stem, and a lock taken on that spelling would be a key
    // no writer shares — the file would not be excluded at all. Resolve →
    // read → lock the parsed id → re-read and require the same id, so the
    // key is the one the bytes demand and the token check binds to the file
    // the lock covers.
    let text = fs::read_to_string(&path)?;
    let resolved = parse_issue(&crate::graph::vault_relative_path(vault, &path), &text)?;
    let _lock = crate::edit_batch::lock_issue(vault, &resolved.id)?;
    // Under the lock: the token binds to the file the lock is held for.
    // The dual check (the checked writers' contract) accepts either the
    // canonical render token or the raw-bytes token of the file — the
    // token the unified numbered read serves.
    let text = fs::read_to_string(&path)?;
    let parsed = parse_issue(&crate::graph::vault_relative_path(vault, &path), &text)?;
    if parsed.id != resolved.id {
        return Err(IssueError::IdentityChanged {
            target: crate::graph::vault_relative_path(vault, &path),
            expected: resolved.id,
            found: parsed.id,
        });
    }
    check_issue_version_on_disk(vault, &parsed, expected_version).map_err(IssueError::from)?;
    fs::remove_file(&path)?;
    crate::archive::compact_to_trash(vault, &parsed)?;
    Ok(crate::archive::trash_archive_path_for(
        vault,
        parsed.project.as_deref(),
    ))
}

/// Test-only fault-injection seam for the restore concurrency test.
/// Compiled only under debug assertions (the dev profile drives the
/// whole suite there — `debug-assertions = true`); absent from release
/// builds, where it would otherwise be dead API.
///
/// Every function here is a production no-op unless armed by a test:
/// arming does not change restore behavior, it only gives the driver a
/// rendezvous to hold the restore (which, in the fixed build, still holds
/// the per-issue lock) between the resurrection write and the checked
/// prune — so the delete-racer can be driven into the write→prune window
/// deterministically and, on code without the lock-span fix, reproduce
/// the NEITHER-state (entity in neither the live layout nor the trash
/// log).
#[cfg(debug_assertions)]
#[doc(hidden)]
#[allow(missing_docs, clippy::module_name_repetitions)]
pub mod test_seams {
    use std::sync::{Arc, Barrier, Mutex};

    /// The optional rendezvous between the resurrection write and the
    /// checked prune. A test arms it once per driver run; replace-on-remove
    /// keeps a stale, already-released barrier from leaking into the next
    /// test.
    static RESTORE_PRUNE_HOLD: Mutex<Option<Arc<Barrier>>> = Mutex::new(None);

    /// Arm the write→prune rendezvous (`restore_issue` blocks on it);
    /// `None` would disarm it (not exposed — every driver re-arms its own).
    pub fn set_restore_prune_barrier(barrier: Arc<Barrier>) {
        if let Ok(mut hold) = RESTORE_PRUNE_HOLD.lock() {
            *hold = Some(barrier);
        }
    }

    /// The seam `restore_issue` calls between `write_issue_locked` and
    /// `remove_trash_record_checked`. Returns immediately unless a test
    /// armed a barrier.
    pub fn hold_before_restore_prune() {
        if let Ok(guard) = RESTORE_PRUNE_HOLD.lock()
            && let Some(barrier) = guard.as_ref()
        {
            barrier.wait();
        }
    }
}

/// Restore a trashed issue from the archive: the trash
/// record is rehydrated to a live issue file and the record is pruned
/// from the trash log. The round-trip preserves content — the issue is
/// written back with the exact state it was deleted in (title, body,
/// labels, priority, status, history, extra fields), so no data is lost
/// on delete → restore. A trashed id whose live file was re-created
/// refuses the restore loudly ([`IssueError::Exists`]) rather than
/// clobbering it. A trashed issue whose recorded status is an archive
/// status (e.g. closed) is restored to that archive state via the
/// canonical writer (`write_issue` re-compacts archive-status issues) —
/// the rejection is faithful, not a relocation.
///
/// A reference that names a `managed_paths:` register entry is refused
/// ([`IssueError::Registered`]) rather than reported as an empty trash
/// log: the entry cannot be trashed, so no trash record can match it.
///
/// The per-issue key is the trash record's `id`, and it is canonical by
/// construction: the trash fold matches records by exact id, so any record
/// this restore can resolve carries exactly the id it locks, and a spelling
/// that names no record mutates nothing.
///
/// # Errors
///
/// [`IssueError::Registered`] when the reference names a register entry
/// and no trash record matches it; [`IssueError::NotFound`] when no trash
/// record matches; [`IssueError::Exists`] when the id is trashed AND a
/// live file already exists for it; [`IssueError::Io`] on filesystem
/// errors.
pub fn restore_issue(vault: &crate::vault::Vault, id_or_stem: &str) -> Result<PathBuf, IssueError> {
    match restore_issue_inner(vault, id_or_stem) {
        // A register key has no trash record by construction (the entry
        // cannot be trashed), so a miss on one names the register rather
        // than the empty trash log. The resolution decides, as it does in
        // the delete belt: an ambiguous reference keeps its candidate
        // list, and only a reference the resolver cannot place falls back
        // to the raw key.
        Err(IssueError::NotFound(message)) => {
            let names_register = match crate::target::resolve_issue(vault, id_or_stem) {
                Ok(target) => target.protection_context(vault).is_registered(),
                Err(error @ crate::target::TargetError::Ambiguous { .. }) => {
                    return Err(error.into());
                }
                Err(_) => crate::target::registered_reference(vault, id_or_stem),
            };
            if names_register {
                Err(IssueError::Registered {
                    operation: "restore",
                    path: id_or_stem.to_string(),
                })
            } else {
                Err(IssueError::NotFound(message))
            }
        }
        other => other,
    }
}

fn restore_issue_inner(
    vault: &crate::vault::Vault,
    id_or_stem: &str,
) -> Result<PathBuf, IssueError> {
    let id = normalize_id(id_or_stem);
    // The whole restore RMW — trash read → Exists guard →
    // resurrection → checked prune — runs under ONE per-issue flock. A
    // concurrent delete of the just-resurrected file can therefore never
    // interleave between the resurrection and the prune; without the lock
    // the prune's version compare cannot distinguish the interleaved
    // same-version re-trash (resurrection is a verbatim rehydration) and
    // would prune the re-trash, leaving the entity in NEITHER the live
    // layout NOR the trash log. Lock order issue→archive matches
    // `delete_issue_checked`'s issue→compact order (no deadlock class; no
    // inverse acquisition is introduced).
    //
    // The key is the record's id, and it is canonical by construction: the
    // trash fold matches records by exact id, so any record this restore can
    // resolve carries exactly the id locked here, and a spelling that names
    // no record mutates nothing. Unlike the live-file delete there is no
    // pre-lock read to revalidate, because the fold cannot answer an id
    // other than the one it was asked for.
    let _lock = crate::edit_batch::lock_issue(vault, id)?;
    let record = crate::archive::read_trashed(vault, id)?.ok_or_else(|| {
        IssueError::NotFound(format!(
            "{id}: no trashed issue (use read with an archived id to inspect)"
        ))
    })?;
    // Clobber guard: a re-created live file must not be overwritten.
    if find_issue_path(vault, id).is_ok() {
        return Err(IssueError::Exists(id.to_string()));
    }
    // Write first, then prune: if the prune fails the issue is live AND
    // still in trash (recoverable); the reverse order could lose data.
    // The write is the lock-held variant (no nested per-issue acquire).
    let path = write_issue_locked(vault, &record)?;
    // Test-only seam — holds the restore (which in the fixed
    // build still holds the per-issue lock) between the resurrection
    // write and the checked prune so the concurrency test can drive a
    // delete into the window deterministically. No-op unless armed;
    // compiled out of release builds (debug_assertions off).
    #[cfg(debug_assertions)]
    test_seams::hold_before_restore_prune();
    // COMPLETE-RMW prune: under the per-trash-log flock the
    // effective record is re-read and compared to the state just
    // resurrected. A concurrent re-trash that appended a newer record is
    // never silently pruned — the checked prune refuses loudly
    // (the stale archive precondition) and the newer record survives, so a
    // stale restore cannot undo a delete that landed mid-restore.
    crate::archive::remove_trash_record_checked(vault, &record).map_err(IssueError::from)?;
    Ok(path)
}

/// Persist the post-editor repair for `issue edit`, closing the
/// lost-update window: under the per-issue cross-process
/// lock the edited file is re-read, re-validated, and rewritten as the
/// canonical render, with `updated_at` and an appended `## History`
/// entry carrying ONE shared stamp — the issue-side managed pair,
/// mirroring the doc write path. The strip-on-write migration of the
/// obsolete `content_hash`/`word_count` keys falls out of the render:
/// both are reserved keys, never
/// re-emitted. The lock spans the whole read-modify-write cycle, so a
/// concurrent MCP mutation can never interleave between the post-editor
/// read and the repaired write — a direct `fs::write` would take no lock
/// and write non-atomically.
///
/// The hold is `issue:<id>` alone, and it must stay that way: the repair
/// mover takes its path keys and then the issue key, so acquiring a path
/// key inside this hold would invert that order and deadlock.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors; [`IssueError::Parse`] when
/// the edited file does not parse as an issue, or its canonical render
/// would not.
pub fn repair_after_editor_edit(
    vault: &crate::vault::Vault,
    id: &str,
    path: &Path,
) -> Result<(), IssueError> {
    let _lock = crate::edit_batch::lock_issue(vault, id)?;
    let text = fs::read_to_string(path)?;
    let mut issue = parse_issue(&crate::graph::vault_relative_path(vault, path), &text)?;
    // The managed pair rides one stamp: `record_change` bumps
    // `updated_at` and appends the History entry from the same value, so
    // the bump can never outrun the last entry (the pairing the doc
    // write path emits and `nask vault doctor` asserts).
    let stamp = now_rfc3339();
    issue.record_change(&stamp, "updated");
    let repaired = render_issue(&issue);
    // The canonical writer's render gate: the repaired document must
    // re-parse before any byte is written.
    crate::parse::refuse_unparseable_render(
        &issue.id,
        parse_issue(&crate::graph::vault_relative_path(vault, path), &repaired).err(),
    )
    .map_err(|error| IssueError::Parse(error.to_string()))?;
    crate::edit_batch::write_atomic(path, &repaired)?;
    Ok(())
}

/// Diagnose layout problems across `issues/`: files directly
/// in `issues/` (outside a status subdirectory) and files whose containing
/// status directory disagrees with their frontmatter `status`. Files that
/// do not parse or carry an unknown status are skipped — those are
/// reported by the parse/value checks instead.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors.
pub fn layout_findings(vault: &crate::vault::Vault) -> Result<Vec<LayoutFinding>, IssueError> {
    let mut findings = Vec::new();
    for path in crate::index::markdown_files(vault, &vault.issues_dir())? {
        let Some(dir) = path.parent().and_then(|p| p.file_name()) else {
            continue;
        };
        // A walked path that cannot be read is a scan failure, not a silent
        // skip: the same tree aborts the full scan, and a repair that
        // skipped it would report a refusal row beside a state the check
        // cannot read. A path that vanished between the walk and the read
        // is the one case that is not a failure.
        let Some(status) = frontmatter_status(&path)? else {
            continue;
        };
        // An unknown status has no canonical directory — the value checks
        // own those reports.
        if IssueStatus::from_str(&status).is_err() {
            continue;
        }
        let dir_name = dir.to_string_lossy();
        let known = ALL_STATUSES.iter().any(|s| status_dir(*s) == dir_name);
        let kind = if !known {
            LayoutFindingKind::FlatLayout
        } else if dir_name != status {
            LayoutFindingKind::DirStatusMismatch
        } else {
            continue;
        };
        let id = layout_id_from_stem(path.file_stem().and_then(OsStr::to_str).unwrap_or_default());
        findings.push(LayoutFinding {
            path,
            id,
            status,
            kind,
        });
    }
    Ok(findings)
}

/// The id a misplaced file's stem carries.
///
/// The stem is either `<PREFIX>-<code>` (legacy, any code length) or
/// `<PREFIX>-<code>-<slug>` (slug-based). The id is the prefix plus the
/// FIRST alphanumeric run after the prefix dash — stopping at the slug's
/// first dash (a legacy 4/5-char ID with a slug must not be read as the
/// whole stem, or a repair would append the slug a second time). A run of
/// 6+ chars takes the 6-char fast path (truncate to
/// [`crate::ids::DEFAULT_ID_LENGTH`]).
fn layout_id_from_stem(stem: &str) -> String {
    let Some((prefix, code)) = stem.split_once('-') else {
        return stem.to_string();
    };
    let code_len = code.chars().take_while(char::is_ascii_alphanumeric).count();
    if code_len >= crate::ids::DEFAULT_ID_LENGTH {
        format!("{prefix}-{}", &code[..crate::ids::DEFAULT_ID_LENGTH])
    } else if code_len > 0 {
        format!("{prefix}-{}", &code[..code_len])
    } else {
        stem.to_string()
    }
}

/// The outcome of one repair area's fixpoint run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RepairOutcome {
    /// Every landed move as `(source, destination)`, in pass order.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// The residual planned moves whose destination is occupied — the
    /// refusals a run leaves behind, in the final plan's order. A refusal
    /// an earlier pass could not land but a later pass could is not
    /// residual and never appears here.
    pub refused: Vec<(PathBuf, PathBuf)>,
}

/// Test-only seams around one repair's fixpoint. Production callers use
/// [`RepairHooks::default`], whose hooks do nothing.
///
/// The hooks exist because the two states the contract pins — a
/// destination that goes stale between the plan and the move, and a
/// finding set that never shrinks — cannot be produced by the repair
/// itself. They are the same seam shape as the doc move transaction's
/// `doc_rename_checked_with_hook_for_test`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct RepairHooks<'a> {
    /// Run after each pass derives its plan and before its first move.
    pub after_plan: &'a dyn Fn(usize),
    /// Run after each pass that landed at least one move.
    pub after_pass: &'a dyn Fn(usize),
}

impl Default for RepairHooks<'_> {
    fn default() -> Self {
        Self {
            after_plan: &|_pass| {},
            after_pass: &|_pass| {},
        }
    }
}

/// Whether `path` is occupied — decided by path existence alone.
///
/// `fs::symlink_metadata` answers for the directory entry itself, so a
/// **dangling symlink counts as occupied** where `Path::exists` (which
/// follows the link) reports it absent (ADR-0033 O8). No mtime and no byte
/// comparison exists: an identical-bytes copy is occupied too.
///
/// # The case-folding boundary
///
/// The comparison is byte-exact, so the answer is the *filesystem's*: on a
/// case-sensitive filesystem a destination that differs from an existing
/// entry only by letter case is free, and the move lands beside it — two
/// case-variant copies, named by the report-only duplicate check
/// (`[ID-DUPLICATE]`) and by the portability check (`[COLLISION]`). On a
/// case-insensitive filesystem the same destination is occupied and the
/// move is refused. This repair does not fold case: naming the boundary
/// is honest about the outcome, and folding would decide a collision the
/// user has not decided (the same reason no repair picks an authority
/// between two copies). Case-insensitive collision detection is its own
/// decision, not a detail of this guard.
pub(crate) fn is_occupied(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The frontmatter `id` of a document's bytes, when the frontmatter parses
/// and carries a non-empty scalar id.
///
/// This is the field [`parse_issue`] reads, taken through the
/// [`frontmatter_status`] shape instead of through that function: the key set
/// needs one field, and the whole field-set enforcement decides nothing the
/// key set needs.
fn frontmatter_id(text: &str) -> Option<String> {
    let (frontmatter, _) = split_frontmatter(text)?;
    let yaml: Mapping = serde_yaml::from_str(frontmatter).ok()?;
    yaml.get(Value::String("id".to_string()))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// The per-issue key set the mover must hold for the file at `source`:
/// the frontmatter `id` of its bytes plus, when it differs, the id the
/// file's stem carries ([`layout_id_from_stem`]) — ascending and
/// deduplicated.
///
/// The stem member is not a writer address family: no writer locks a stem.
/// It is the id the destination derivation carries and the id the
/// per-issue writer's stale-copy sweep matches the stem against
/// ([`stem_addresses_id`]), so a file whose two ids diverge can be removed
/// by a writer keyed by either. Taking both closes both.
///
/// `None` when the bytes carry no frontmatter id: no issue key covers the
/// file, and renaming it under no key is the lost move the key exists to
/// prevent, so the mover defers instead. An empty `id:` value counts as
/// none — `parse_issue` accepts it as a string, so a layout finding can
/// carry it, and no writer key exists for it.
fn move_issue_keys(source: &Path, text: &str) -> Option<Vec<String>> {
    let frontmatter = frontmatter_id(text)?;
    let stem_id = source
        .file_stem()
        .and_then(OsStr::to_str)
        .map(layout_id_from_stem);
    let mut ids = vec![frontmatter];
    if let Some(stem_id) = stem_id {
        ids.push(stem_id);
    }
    ids.sort();
    ids.dedup();
    Some(ids)
}

/// Acquire `ids` as one ascending, deduplicated per-issue key pass and
/// return the guards. The caller binds them to a named local so they live
/// to the move; binding to `_` would drop them immediately.
///
/// One pass, sorted, is what keeps two movers with mirrored divergent id
/// pairs from acquiring in opposite orders.
fn lock_issue_ids_sorted(
    vault: &crate::vault::Vault,
    ids: &[String],
) -> std::io::Result<Vec<std::fs::File>> {
    let mut keys = ids.to_vec();
    keys.sort();
    keys.dedup();
    let mut guards = Vec::with_capacity(keys.len());
    for id in &keys {
        guards.push(crate::edit_batch::lock_issue(vault, id)?);
    }
    Ok(guards)
}

/// The state of one planned repair move.
enum MoveState {
    /// The file landed at its planned canonical destination.
    Moved,
    /// The destination is occupied: the repair refuses, path-exact.
    Refused,
    /// The move landed nothing: the holds are released and the next pass
    /// re-plans.
    ///
    /// A deferral is one of: the source vanished under the holds; its bytes
    /// carry no frontmatter `id` (no issue key covers the file); the re-read
    /// under the issue hold demands a different key set than the one
    /// acquired (the file's identity changed); or the destination re-derived
    /// from the re-read is no longer the planned one.
    ///
    /// The deferral is bounded by the plan's own convergence, not by the pass
    /// bound: a plan that lands nothing and re-plans to itself ends the run
    /// (the replan-equality break), and a file whose identity no longer
    /// matches the plan simply leaves the next plan. A persistent deferral
    /// therefore ends a run with the file unmoved and no
    /// [`IssueError::RepairNotConverging`] — [`RepairOutcome`] carries no
    /// deferral member, so a library caller sees a completed run that moved
    /// nothing, while the doctor re-plans and reports the residual.
    Deferred,
}

/// Move one issue file to its planned canonical destination, guarded, in
/// the vault's landing-key order — the landing directory first, then the file
/// class ascending, then the issue class ascending:
///
/// 1. `path:<destination dir>` — the name namespace the landing allocates
///    in (a directory that does not exist yet is still lockable: the key
///    file lives in `.nask/locks/`, and the directory is created only after
///    the occupancy check).
/// 2. `[source, destination]` as one ascending, deduplicated file-key pass.
/// 3. The issue keys of the source's bytes ([`move_issue_keys`]) as one
///    ascending, deduplicated pass.
///
/// The two path keys are taken before the source is read, so that read is
/// protected by the path keys alone, and an issue-keyed writer takes none of
/// them. The issue key therefore lands after the read and before the
/// re-derive: the id is only known from the bytes. Under all three holds the
/// source is re-read, the acquired key set is compared to the set the re-read
/// demands, and the destination is **re-derived from its current bytes**. Any
/// difference defers, and the re-derived path must equal the planned
/// `PathBuf` exactly — a changed slug or title inside an unchanged directory
/// defers just as a changed status or project does — so a repair never acts
/// on a key set that does not cover the file or the destination it uses. The
/// occupancy check and the rename then run in the same critical section. A
/// plan entry whose `planned` already equals `source` takes no key at all:
/// there is nothing to move, so there is nothing to order against a writer.
///
/// # The invariant the order protects
///
/// No holder of `issue:<id>` acquires a `path:` key that names a content file
/// or a destination directory. The archive-log path key is the one permitted,
/// terminal acquisition (`issue → archive`), which is what keeps the class
/// relation a strict order — directory, file, issue, archive log — and the
/// order acyclic.
///
/// # The boundary of "never replace"
///
/// The refusal holds against **cooperating vault writers reachable from the
/// repair and rename paths**: those writers take the destination directory
/// key, the same file keys, and the issue key this mover now holds, so no
/// other nask process can land between the check and the rename. It does not
/// cover a mutator outside that set — the tokenless `delete_issue` and
/// `compact_on_close` remove a markdown file without the issue key, and
/// `persist_archived_batch`'s materialized route writes issue markdown
/// holding only the archive-log key. It also does not hold against a writer
/// that takes no key at all (a hand-run `mv`, an editor's save): no
/// portable primitive makes check-then-rename atomic against one, and
/// `hard_link` + `unlink` would trade the move's single-step crash
/// atomicity for that exclusion. The repair keeps `fs::rename`.
fn guarded_move(
    vault: &crate::vault::Vault,
    source: &Path,
    planned: &Path,
    rederive: &dyn Fn(&Path, &str) -> Option<PathBuf>,
) -> Result<MoveState, IssueError> {
    if planned == source {
        return Ok(MoveState::Deferred);
    }
    let Some(destination_dir) = planned.parent() else {
        return Ok(MoveState::Deferred);
    };
    let _dir_lock = crate::edit_batch::lock_target_path(vault, destination_dir)?;
    let _file_locks = crate::edit_batch::lock_path_keys_sorted(
        vault,
        &[source.to_path_buf(), planned.to_path_buf()],
    )?;
    let Ok(text) = fs::read_to_string(source) else {
        // The source vanished under the hold: the next pass re-plans.
        return Ok(MoveState::Deferred);
    };
    // The first read is protected by the path keys alone. Take the issue
    // keys the bytes demand, then re-read and require the acquired set to
    // still be the one the bytes demand: a file whose identity changed
    // while the key was acquired is not covered by that key.
    let Some(acquired) = move_issue_keys(source, &text) else {
        return Ok(MoveState::Deferred);
    };
    let _issue_locks = lock_issue_ids_sorted(vault, &acquired)?;
    let Ok(text) = fs::read_to_string(source) else {
        return Ok(MoveState::Deferred);
    };
    if move_issue_keys(source, &text) != Some(acquired) {
        return Ok(MoveState::Deferred);
    }
    if rederive(source, &text).as_deref() != Some(planned) {
        return Ok(MoveState::Deferred);
    }
    if is_occupied(planned) {
        return Ok(MoveState::Refused);
    }
    fs::create_dir_all(destination_dir)?;
    fs::rename(source, planned)?;
    Ok(MoveState::Moved)
}

/// Run one repair area to its fixpoint: re-plan, guarded-move each entry,
/// repeat while a pass changes anything.
///
/// The bound is the initial plan's length plus one. Every landing strictly
/// shrinks the misplaced set, so a run that still has work on the pass after
/// the bound means something is re-creating findings underneath the repair —
/// a loud [`IssueError::RepairNotConverging`], never a silent loop. A pass
/// that lands nothing ends the loop normally **unless** a deferral changed
/// the plan, in which case the fresh plan is the next pass's work.
fn run_repair(
    vault: &crate::vault::Vault,
    plan: &dyn Fn() -> Result<Vec<(PathBuf, PathBuf)>, IssueError>,
    rederive: &dyn Fn(&Path, &str) -> Option<PathBuf>,
    hooks: &RepairHooks<'_>,
) -> Result<RepairOutcome, IssueError> {
    let mut outcome = RepairOutcome::default();
    let mut pending = plan()?;
    // The contract's bound: the initial finding count plus one.
    let bound = pending.len().saturating_add(1);
    let mut pass = 0usize;
    loop {
        if pending.is_empty() {
            break;
        }
        pass += 1;
        if pass > bound {
            return Err(IssueError::RepairNotConverging { bound });
        }
        (hooks.after_plan)(pass);
        let mut landed = Vec::new();
        for (source, destination) in &pending {
            match guarded_move(vault, source, destination, rederive)? {
                MoveState::Moved => landed.push((source.clone(), destination.clone())),
                MoveState::Refused | MoveState::Deferred => {}
            }
        }
        if landed.is_empty() {
            let replanned = plan()?;
            if replanned == pending {
                pending = replanned;
                break;
            }
            pending = replanned;
            continue;
        }
        outcome.moved.extend(landed);
        (hooks.after_pass)(pass);
        pending = plan()?;
    }
    // The residuals are the final plan's occupied destinations: a refusal an
    // earlier pass could not land but a later pass could is not residual.
    outcome.refused = pending
        .into_iter()
        .filter(|(_, destination)| is_occupied(destination))
        .collect();
    Ok(outcome)
}

/// The canonical destination a misplaced issue file deserves, derived from
/// its current bytes: the frontmatter status, slug and project, with the id
/// its stem carries. `None` when the file yields no destination (it does not
/// parse, or carries an unknown status) — the repair defers.
fn layout_destination(vault: &crate::vault::Vault, source: &Path, text: &str) -> Option<PathBuf> {
    let issue = parse_issue(&crate::graph::vault_relative_path(vault, source), text).ok()?;
    let id = layout_id_from_stem(
        source
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or_default(),
    );
    Some(issue_path_for(
        vault,
        issue.project.as_deref(),
        issue.status,
        &id,
        &issue.slug,
    ))
}

/// The planned moves of the `layout` repair: every finding's source and the
/// canonical destination its bytes derive — the read-only half a dry run
/// projects.
///
/// The derivation reads only the source's bytes and the id its stem carries,
/// and a repair never edits a file, so a file landed at its canonical
/// destination is never itself a finding and the plan is unchanged by the
/// repair's own moves. That is what makes the dry-run projection exact.
///
/// # Errors
///
/// [`IssueError::Io`] / [`IssueError::Index`] on filesystem or walk errors.
pub fn layout_move_plan(
    vault: &crate::vault::Vault,
    findings: &[LayoutFinding],
) -> Result<Vec<(PathBuf, PathBuf)>, IssueError> {
    let mut plan = Vec::new();
    for finding in findings {
        let Ok(text) = fs::read_to_string(&finding.path) else {
            continue;
        };
        let Some(destination) = layout_destination(vault, &finding.path, &text) else {
            continue;
        };
        if destination != finding.path {
            plan.push((finding.path.clone(), destination));
        }
    }
    Ok(plan)
}

/// The read-only simulated tree a dry run projects against: the path
/// relocations the planned repairs would land, layered over the real tree.
///
/// A dry run writes nothing, so the overlay carries the moves alone — a
/// vacated path is absent although its file is still on disk, and a created
/// path is present with the bytes of the file it came from. Because a
/// repair moves a file and never edits it, every simulated path resolves to
/// bytes that are still readable at their original location.
///
/// The overlay is what lets one area's projection be the next area's input:
/// the checks read the tree through it, so the composed run is projected in
/// the order the fix runs.
#[derive(Debug, Default, Clone)]
pub struct TreeOverlay {
    /// Paths a projected move vacated, in the spelling the plan supplied.
    removed: std::collections::BTreeSet<PathBuf>,
    /// The alias-free keys of the vacated paths: two spellings of one file
    /// (a walked docs root and its resolved target) share one key.
    removed_keys: std::collections::BTreeSet<PathBuf>,
    /// Projected paths, each mapped to the real path its bytes live at.
    added: std::collections::BTreeMap<PathBuf, PathBuf>,
    /// The alias-free keys of the projected paths, each mapped to the real
    /// path its bytes live at.
    added_keys: std::collections::BTreeMap<PathBuf, PathBuf>,
}

/// The alias-free key the overlay compares paths by: the deepest existing
/// ancestor canonicalised with the remaining components literal, so a path
/// that does not exist yet still keys against its would-be directory.
fn overlay_key(path: &Path) -> PathBuf {
    #[cfg(test)]
    OVERLAY_KEY_PROBES.with(|probes| probes.set(probes.get() + 1));
    crate::doc::resolve_existing_prefix(path).unwrap_or_else(|| path.to_path_buf())
}

// Counts alias-key probes in unit tests so the empty-overlay fast path is
// observable without a filesystem probe.
#[cfg(test)]
thread_local! {
    static OVERLAY_KEY_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn overlay_key_probes() -> usize {
    OVERLAY_KEY_PROBES.with(std::cell::Cell::get)
}

impl TreeOverlay {
    /// Whether the projection landed no move, so the simulated tree IS the
    /// real one.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.added.is_empty()
    }

    /// Whether `path` is present — or occupied — in the simulated tree.
    ///
    /// A path the projection created is present even though no file exists
    /// there yet; a path it vacated is absent even though the file is still
    /// on disk; anything else is the real filesystem's answer. Both sides
    /// compare in their alias-free form, so a destination spelled through
    /// the resolved target sees a source vacated through the walked root.
    #[must_use]
    pub fn occupies(&self, path: &Path) -> bool {
        let key = overlay_key(path);
        if self.added_keys.contains_key(&key) {
            true
        } else if self.removed_keys.contains(&key) {
            false
        } else {
            is_occupied(path)
        }
    }

    /// Record one projected move. A path that was itself projected is
    /// relocated in place, so a chain keeps resolving to bytes on disk.
    fn land(&mut self, source: &Path, destination: &Path) {
        let source_key = overlay_key(source);
        let origin = match self.added_keys.remove(&source_key) {
            Some(origin) => {
                if let Some(walked) = self
                    .added
                    .iter()
                    .find(|(key, _)| overlay_key(key) == source_key)
                    .map(|(key, _)| key.clone())
                {
                    self.added.remove(&walked);
                }
                origin
            }
            None => source.to_path_buf(),
        };
        self.removed.insert(source.to_path_buf());
        self.removed_keys.insert(source_key);
        self.added.insert(destination.to_path_buf(), origin.clone());
        self.added_keys.insert(overlay_key(destination), origin);
    }

    /// The real path holding the bytes a simulated path carries: the
    /// original file a projected path was moved from, and `path` itself
    /// for a path the projection did not land.
    #[must_use]
    pub fn origin<'a>(&'a self, path: &'a Path) -> &'a Path {
        if self.added_keys.is_empty() {
            return path;
        }
        self.added_keys
            .get(&overlay_key(path))
            .map_or(path, PathBuf::as_path)
    }

    /// Whether a projected move vacated `path`, compared alias-free.
    fn is_removed(&self, path: &Path) -> bool {
        if self.removed_keys.is_empty() {
            return false;
        }
        self.removed_keys.contains(&overlay_key(path))
    }
}

/// The read-only projection of one repair plan's fixpoint: the moves the fix
/// would land, and the residual pairs it could not.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RepairProjection {
    /// The moves the fix would land, in fixpoint order.
    pub movable: Vec<(PathBuf, PathBuf)>,
    /// The residual pairs. Every one's destination is occupied in the
    /// projected state, so a dry run never projects a repair the fix cannot
    /// perform.
    pub residual: Vec<(PathBuf, PathBuf)>,
}

/// Project a repair plan's fixpoint read-only: simulate each move (vacate
/// the source, occupy the destination) and repeat until no pair can land.
///
/// A movable `a → b, b → c` chain projects clean because the simulation
/// frees `b` when `b → c` lands — the same fixpoint the fix reaches. Every
/// landed move is also applied to `overlay`, so the caller's next area
/// projects against the tree this one ends on; pass a fresh overlay for an
/// area the run projects alone.
#[must_use]
pub fn project_repair_plan(
    plan: &[(PathBuf, PathBuf)],
    overlay: &mut TreeOverlay,
) -> RepairProjection {
    let mut moved = Vec::new();
    let mut pending = plan.to_vec();
    loop {
        let mut progress = false;
        let mut next = Vec::new();
        for (source, destination) in pending {
            if overlay.occupies(&destination) {
                next.push((source, destination));
            } else {
                overlay.land(&source, &destination);
                moved.push((source, destination));
                progress = true;
            }
        }
        pending = next;
        if !progress {
            break;
        }
    }
    RepairProjection {
        movable: moved,
        residual: pending,
    }
}

/// Repair the layout: move each misplaced issue file to its canonical status
/// directory, refusing an occupied destination.
///
/// Each pass re-plans from the tree, so the chain `a → b, b → c` converges to
/// `c` whichever order the scan reaches it in, and the symmetric `a ↔ b`
/// case converges to two refusals rather than a chosen winner. Idempotent —
/// re-running on a converged tree moves nothing.
///
/// A destination is **refused**, never replaced: occupancy is path existence
/// (`fs::symlink_metadata`, so a dangling symlink counts), no mtime is read
/// and no bytes are compared, and an identical-bytes copy is refused too. The
/// comparison is byte-exact, so its answer is the filesystem's: a destination
/// differing from an existing entry only by letter case is free on a
/// case-sensitive filesystem and occupied on a case-insensitive one. The
/// guarantee holds against cooperating vault writers reachable from the
/// repair path, which take the destination directory key, the
/// source/destination file keys, and the file's issue key (the frontmatter
/// `id` plus the stem's id when the two differ) around the check and the
/// rename; it does not hold against a writer that takes no key at all (see
/// `guarded_move`).
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors; [`IssueError::RepairNotConverging`]
/// when the finding set does not shrink within the fixpoint bound.
pub fn fix_layout(vault: &crate::vault::Vault) -> Result<RepairOutcome, IssueError> {
    fix_layout_hooked(vault, &RepairHooks::default())
}

/// [`fix_layout`] with the test hooks (see [`RepairHooks`]).
#[doc(hidden)]
pub fn fix_layout_with_hooks_for_test(
    vault: &crate::vault::Vault,
    hooks: &RepairHooks<'_>,
) -> Result<RepairOutcome, IssueError> {
    fix_layout_hooked(vault, hooks)
}

pub(crate) fn fix_layout_hooked(
    vault: &crate::vault::Vault,
    hooks: &RepairHooks<'_>,
) -> Result<RepairOutcome, IssueError> {
    run_repair(
        vault,
        &|| layout_move_plan(vault, &layout_findings(vault)?),
        &|source, text| layout_destination(vault, source, text),
        hooks,
    )
}

/// Doctor migration: rename legacy `issues/<status>/<ID>.md` files to
/// `<ID>-<slug>.md` by deriving the slug from the frontmatter title, refusing
/// an occupied destination.
///
/// The same refusal rule as [`fix_layout`] applies — path-exact occupancy via
/// `symlink_metadata`, no mtime, no byte comparison, no replace — and the
/// same guarded critical section (destination directory key first, then the
/// source and destination file keys, then the issue key of the bytes), with
/// the destination re-derived from the source's current title under the
/// holds. A title that changes after the plan leaves the planned filename
/// stale inside an unchanged directory, so the whole re-derived `PathBuf` is
/// compared, not its parent.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors; [`IssueError::RepairNotConverging`]
/// when the candidate set does not shrink within the fixpoint bound.
pub fn fix_slug_migration(vault: &crate::vault::Vault) -> Result<RepairOutcome, IssueError> {
    fix_slug_migration_hooked(vault, &RepairHooks::default())
}

/// [`fix_slug_migration`] with the test hooks (see [`RepairHooks`]).
#[doc(hidden)]
pub fn fix_slug_migration_with_hooks_for_test(
    vault: &crate::vault::Vault,
    hooks: &RepairHooks<'_>,
) -> Result<RepairOutcome, IssueError> {
    fix_slug_migration_hooked(vault, hooks)
}

pub(crate) fn fix_slug_migration_hooked(
    vault: &crate::vault::Vault,
    hooks: &RepairHooks<'_>,
) -> Result<RepairOutcome, IssueError> {
    run_repair(
        vault,
        &|| slug_migration_candidates(vault),
        &slug_destination,
        hooks,
    )
}

/// The `<ID>-<slug>.md` destination a legacy id-only stem deserves, derived
/// from its current title. `None` when the file yields no destination (no
/// frontmatter, no title, a title that slugifies to nothing, or a destination
/// equal to the source) — the repair defers.
fn slug_destination(source: &Path, text: &str) -> Option<PathBuf> {
    let id = source.file_stem().and_then(OsStr::to_str)?;
    let (frontmatter, _) = split_frontmatter(text)?;
    let yaml: Mapping = serde_yaml::from_str(frontmatter).ok()?;
    let title = yaml
        .get(Value::String("title".to_string()))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let slug = crate::ids::slugify(title);
    if slug.is_empty() {
        return None;
    }
    let destination = source
        .parent()
        .unwrap_or(Path::new("."))
        .join(crate::ids::issue_filename(id, &slug));
    (destination != source).then_some(destination)
}

/// The legacy ID-only issue stems doctor's slug migration would rename,
/// as `(current, target)` pairs — the read-only half of
/// [`fix_slug_migration`] (the `slugs` area's check and the dry run's plan).
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors — including an entry the walk
/// returned but the read cannot open (a symlink loop), which is a scan
/// failure rather than a silent skip.
pub fn slug_migration_candidates(
    vault: &crate::vault::Vault,
) -> Result<Vec<(PathBuf, PathBuf)>, IssueError> {
    slug_migration_candidates_in(vault, &TreeOverlay::default())
}

/// [`slug_migration_candidates`] over a simulated tree: a path a projected
/// move vacated is absent, and a path a projected move created is enumerated
/// with the bytes of the file it came from.
///
/// This is what composes the two areas' projections. The fix runs the layout
/// fixpoint first and re-enumerates these candidates from the tree it leaves,
/// so the projection must enumerate them from the layout overlay's tree —
/// otherwise a relocated candidate is projected at the directory it is about
/// to leave.
///
/// # Errors
///
/// [`IssueError::Io`] on filesystem errors — including an entry the walk
/// returned but the read cannot open (a symlink loop), which is a scan
/// failure rather than a silent skip.
pub fn slug_migration_candidates_in(
    vault: &crate::vault::Vault,
    overlay: &TreeOverlay,
) -> Result<Vec<(PathBuf, PathBuf)>, IssueError> {
    let issues_dir = vault.issues_dir();
    let mut files: Vec<PathBuf> = crate::index::markdown_files(vault, &issues_dir)?
        .into_iter()
        .filter(|path| !overlay.is_removed(path))
        .collect();
    files.extend(
        overlay
            .added
            .keys()
            .filter(|path| path.starts_with(&issues_dir))
            .cloned(),
    );
    files.sort();
    let mut candidates = Vec::new();
    for path in files {
        let Some(stem) = path.file_stem().and_then(OsStr::to_str).map(str::to_string) else {
            continue;
        };
        // The ID is `<PREFIX>-<6-base36>`. A stem with a slug already has a
        // third dash-separated part — skip.
        let id = stem.as_str();
        let parts: Vec<&str> = stem.splitn(3, '-').collect();
        if parts.len() != 2 {
            continue;
        }
        let code = parts[1];
        if code.len() != crate::ids::DEFAULT_ID_LENGTH
            || !code.chars().all(|c| c.is_ascii_alphanumeric())
        {
            continue;
        }
        // Read the file for frontmatter checks. A path that vanished
        // between the walk and the read is skipped; any other read failure
        // is a scan failure, because the full scan aborts on the same tree
        // and the repair must not call the rest of it healthy.
        let text = match fs::read_to_string(overlay.origin(&path)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(IssueError::Io(error)),
        };
        // Compare the PARSED frontmatter values, never raw bytes:
        // nask's own writer quotes scalar strings
        // (`id: "TST-evft5v"`), so a byte comparison skipped the very
        // files the tool wrote. The canonical BOM/CRLF-aware splitter
        // feeds the same YAML parse the rest of the reader uses; a file
        // whose frontmatter does not parse is left for doctor's other
        // checks to report.
        let Some((frontmatter, _)) = split_frontmatter(&text) else {
            continue;
        };
        let Ok(yaml) = serde_yaml::from_str::<Mapping>(frontmatter) else {
            continue;
        };
        // Only rename if the stem matches the frontmatter `id` field
        // exactly (legacy ID-only filename) AND the code portion after
        // the prefix dash looks like a random base36 identifier (contains
        // at least one digit). This prevents double-slugging test
        // fixtures with word-like IDs.
        let id_from_fm = yaml
            .get(Value::String("id".to_string()))
            .and_then(Value::as_str)
            .unwrap_or("");
        if id_from_fm != id {
            continue;
        }
        if !code.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        // The destination derivation is the guarded move's — one function,
        // so the read-only candidate list and the under-hold re-derivation
        // can never disagree about the target.
        let Some(new_path) = slug_destination(&path, &text) else {
            continue;
        };
        candidates.push((path, new_path));
    }
    Ok(candidates)
}

/// The frontmatter `status` string of a file, when the frontmatter parses
/// and carries a scalar status. `None` for anything else (doctor's other
/// checks own those reports).
///
/// # Errors
///
/// [`IssueError::Io`] when the entry exists but cannot be read — a symlink
/// loop is the case: the full scan aborts on the same tree, so the repair
/// must not skip the path and call the rest of it healthy.
fn frontmatter_status(path: &Path) -> Result<Option<String>, IssueError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(IssueError::Io(error)),
    };
    let Some((frontmatter, _)) = split_frontmatter(&text) else {
        return Ok(None);
    };
    let Ok(yaml) = serde_yaml::from_str::<Mapping>(frontmatter) else {
        return Ok(None);
    };
    Ok(yaml
        .get(Value::String("status".to_string()))
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// Read a live issue from the exact path the shared resolver chose.
///
/// [`read_issue`] is a stem resolver (`find_issue_path` matches the file
/// stem, then an `<id>-` prefix). Handing it a frontmatter id discards
/// which file the precedence selected: it can serve another file that
/// shares the id, or fail on a renamed file. A path-resolved target is
/// read here instead.
///
/// # Errors
///
/// [`IssueError::Io`] when the file cannot be read, plus the parse
/// errors of [`parse_issue`].
pub fn read_issue_at(vault: &crate::vault::Vault, path: &Path) -> Result<Issue, IssueError> {
    let text = fs::read_to_string(path)?;
    parse_issue(&crate::graph::vault_relative_path(vault, path), &text)
}

/// Read one issue by id (or file stem), resolving across every status
/// subdirectory first and falling back to the JSONL archive
/// (`issues/.archive/closed.jsonl` and `trash.jsonl`, last line wins)
/// for compacted issues. Markdown always wins over a stale
/// archive record.
///
/// # Errors
///
/// - [`IssueError::NotFound`] when no `issues/<status>/<id>.md` exists
///   and the archive has no record.
/// - [`IssueError::Io`] / [`IssueError::Parse`] on filesystem or parse
///   failures.
pub fn read_issue(vault: &crate::vault::Vault, id_or_stem: &str) -> Result<Issue, IssueError> {
    let id = normalize_id(id_or_stem);
    if let Ok(path) = find_issue_path(vault, id) {
        let text = fs::read_to_string(&path)?;
        return parse_issue(&crate::graph::vault_relative_path(vault, &path), &text);
    }
    if let Some(issue) = crate::archive::read_archived(vault, id)? {
        return Ok(issue);
    }
    Err(IssueError::NotFound(id_or_stem.to_string()))
}

/// List every issue under `<vault>/issues/`, sorted by file path.
///
/// # Errors
///
/// - [`IssueError::Io`] when the issues directory cannot be read.
/// - [`IssueError::Parse`] when any issue file fails to parse.
pub fn list_issues(vault: &crate::vault::Vault) -> Result<Vec<Issue>, IssueError> {
    crate::index::markdown_files(vault, &vault.issues_dir())?
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path)?;
            parse_issue(&crate::graph::vault_relative_path(vault, &path), &text)
        })
        .collect()
}

/// Every issue for hierarchy/rollup purposes: markdown issues plus the
/// archived closed records, so children that compacted still
/// count as closed in rollups. Trash records are excluded (deleted
/// issues leave the hierarchy). `issue list` stays markdown-only — this
/// is the completeness pool for rollups and doctor, not the display list.
///
/// # Errors
///
/// The errors of [`list_issues`]; [`IssueError::Io`] on archive reads.
pub fn list_issues_with_archive(vault: &crate::vault::Vault) -> Result<Vec<Issue>, IssueError> {
    let mut issues = list_issues(vault)?;
    issues.extend(crate::archive::closed_effective_records(vault)?);
    Ok(issues)
}

/// Filter issues by status, type, labels, and parent — the ONE shared
/// issue filter serving the CLI `issue list` porcelain and the `list`
/// tool's issue arm. Co-located with [`sort_issues`], so the
/// status-retain logic has no duplicate in either frontend.
///
/// Semantics: `status` retains an exact [`IssueStatus`] match;
/// `issue_type` retains an exact frontmatter `type` match AFTER a LOUD
/// validation against the vault's type machine (an unknown type is an
/// [`IssueError::UnknownType`] naming the valid types — never a silent
/// empty result); `labels` retains the
/// any-match CLI `--label` semantics (an issue survives when it carries
/// at least one of the wanted labels; an empty slice filters nothing);
/// `parent` retains the issues whose frontmatter `parent` names exactly
/// that id — the live children of one parent. The parent
/// clause is plain filter semantics: an unknown or childless id is an
/// EMPTY result, never an error, and it intersects with the other
/// clauses. A failed filter leaves the input untouched.
///
/// # Errors
///
/// [`IssueError::UnknownType`] when `issue_type` is not configured in
/// the vault's `types:` map.
pub fn filter_issues(
    issues: &mut Vec<Issue>,
    status: Option<IssueStatus>,
    issue_type: Option<&str>,
    labels: &[String],
    parent: Option<&str>,
    machine: &crate::workflow::TypeMachine,
) -> Result<(), IssueError> {
    if let Some(wanted) = issue_type {
        machine.machine_for(wanted)?;
    }
    issues.retain(|issue| {
        let status_match = status.is_none_or(|wanted| issue.status == wanted);
        let type_match = issue_type.is_none_or(|wanted| issue.r#type == wanted);
        let label_match = labels.is_empty()
            || labels
                .iter()
                .any(|wanted| issue.labels.iter().any(|have| have == wanted));
        let parent_match = parent.is_none_or(|wanted| issue.parent.as_deref() == Some(wanted));
        status_match && type_match && label_match && parent_match
    });
    Ok(())
}

/// Sort issues by one of the shared `issue list` sort columns — `id`,
/// `severity`, `priority`, `status`, `created`, `updated`, plus every
/// declared enum field — optionally reversed. Single-source seam: the
/// CLI `issue list` and the MCP `list` tool's issue arm run this one
/// ordering so the transports cannot drift apart.
///
/// Semantics: `severity` sorts highest-impact-first with the priority
/// tiebreak and id ascending on remaining ties (the default column);
/// `priority` sorts highest-first with id ascending on ties; a declared
/// enum field sorts by its rank (declaration order, first = highest)
/// with id ascending on ties; `id`, `status`, `created`, and `updated`
/// sort ascending (status tie-breaks on id). An issue whose declared
/// value is absent or outside the declared set ranks lowest — absence
/// and the explicit unassigned member are the same state. `reverse`
/// flips the final order. A failed sort leaves the input untouched.
///
/// `declared` carries the vault's declared enum fields; an empty map
/// leaves `severity` unassigned for every issue, so the default sort
/// reduces to the priority tiebreak.
///
/// # Errors
///
/// [`IssueError::UnknownSortColumn`] when `sort` names no valid column
/// (the message lists the valid set).
pub fn sort_issues(
    issues: &mut [Issue],
    sort: &str,
    reverse: bool,
    declared: &std::collections::BTreeMap<String, crate::schema::EnumField>,
) -> Result<(), IssueError> {
    match sort {
        "id" => issues.sort_by(|a, b| a.id.cmp(&b.id)),
        "severity" => issues.sort_by(|a, b| {
            declared_rank(b, "severity", declared)
                .cmp(&declared_rank(a, "severity", declared))
                .then_with(|| priority_rank(b, declared).cmp(&priority_rank(a, declared)))
                .then_with(|| a.id.cmp(&b.id))
        }),
        "priority" => {
            issues.sort_by(|a, b| {
                priority_rank(b, declared)
                    .cmp(&priority_rank(a, declared))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        "status" => issues.sort_by(|a, b| {
            a.status
                .to_string()
                .cmp(&b.status.to_string())
                .then_with(|| a.id.cmp(&b.id))
        }),
        "created" => issues.sort_by(|a, b| a.created_at.cmp(&b.created_at)),
        "updated" => issues.sort_by(|a, b| a.updated_at.cmp(&b.updated_at)),
        other if declared.contains_key(other) => {
            issues.sort_by(|a, b| {
                declared_rank(b, other, declared)
                    .cmp(&declared_rank(a, other, declared))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        other => {
            return Err(IssueError::UnknownSortColumn {
                column: other.to_string(),
                valid: valid_sort_columns(declared),
            });
        }
    }
    if reverse {
        issues.reverse();
    }
    Ok(())
}

/// The declared rank of an issue's value for `field`: the rank of the
/// frontmatter value when it is a member of the declared set, else 0.
/// An absent value and an out-of-set value are both unassigned, and
/// unassigned ranks lowest.
fn declared_rank(
    issue: &Issue,
    field: &str,
    declared: &std::collections::BTreeMap<String, crate::schema::EnumField>,
) -> u64 {
    declared
        .get(field)
        .and_then(|spec| {
            issue
                .extra
                .get(Value::String(field.to_string()))
                .and_then(Value::as_str)
                .and_then(|value| spec.rank(value))
        })
        .unwrap_or(0)
}

/// The priority sort key: the declared rank when the vault declares
/// `priority` as an enum field, else the core value's own rank.
fn priority_rank(
    issue: &Issue,
    declared: &std::collections::BTreeMap<String, crate::schema::EnumField>,
) -> u64 {
    declared
        .get("priority")
        .and_then(|spec| spec.rank(issue.priority.as_str()))
        .unwrap_or_else(|| issue.priority.rank())
}

/// The valid sort columns, comma-separated: the fixed set plus every
/// declared enum field.
fn valid_sort_columns(
    declared: &std::collections::BTreeMap<String, crate::schema::EnumField>,
) -> String {
    let mut columns: Vec<String> = ["id", "severity", "priority", "status", "created", "updated"]
        .iter()
        .map(|column| (*column).to_string())
        .collect();
    for name in declared.keys() {
        if !columns.contains(name) {
            columns.push(name.clone());
        }
    }
    columns.join(", ")
}

/// The current time as an RFC3339 UTC timestamp with second precision
/// (e.g. `2026-08-02T02:02:09Z`).
#[must_use]
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Parse an issue from `(path, text)`. `path` is used only for error
/// messages; vault-aware callers pass the vault-relative projection
/// (`graph::vault_relative_path`).
///
/// # Errors
///
/// - [`IssueError::Parse`] when the document has no frontmatter, the
///   frontmatter is invalid YAML, a scalar field has the wrong type, the
///   status is unknown, the priority value is not a member of the named
///   set, or `## Description` is missing.
/// - [`IssueError::MissingField`] when `id`, `title`, `status`,
///   `created_at`, or `updated_at` is absent.
pub fn parse_issue(path: &str, text: &str) -> Result<Issue, IssueError> {
    let (frontmatter, rest) = split_frontmatter(text)
        .ok_or_else(|| IssueError::Parse(format!("{path}: missing frontmatter")))?;
    let yaml: serde_yaml::Mapping = serde_yaml::from_str(frontmatter)
        .map_err(|e| IssueError::Parse(format!("{path}: invalid frontmatter: {e}")))?;

    let id = string_field(&yaml, path, "id")?;
    let title = string_field(&yaml, path, "title")?;
    // `type` is mandatory: a missing or empty value is a loud parse
    // error naming the file and the field. There is no default and no
    // doctor repair, because a silent fallback would admit an untyped
    // issue to the tree.
    let issue_type = match yaml.get(Value::String("type".to_string())) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => {
            return Err(IssueError::Parse(format!(
                "{path}: missing mandatory field: type"
            )));
        }
    };
    let parent = match yaml.get(Value::String("parent".to_string())) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let project = match yaml.get(Value::String("project".to_string())) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let status = status_field(&yaml, path)?;
    let priority = priority_field(&yaml, path)?;
    let labels = labels_field(&yaml, path)?;
    let created_at = string_field(&yaml, path, "created_at")?;
    let updated_at = string_field(&yaml, path, "updated_at")?;
    let related_issues = string_list_field(&yaml, path, "related_issues")?;
    let supersedes = string_list_field(&yaml, path, "supersedes")?;
    let superseded_by = string_list_field(&yaml, path, "superseded_by")?;
    let blocked_by = string_list_field(&yaml, path, "blocked_by")?;
    let blocks = string_list_field(&yaml, path, "blocks")?;

    let (body, history, comments_rest) = body_and_history(path, rest)?;
    // The `## Comments` section lives after `## History` in the document;
    // `comments_rest` starts at the History heading. A present-but-
    // unparseable section is a loud parse error (the next render would
    // otherwise overwrite it silently), matching the doc-side contract.
    let comments = crate::comment::comments(comments_rest)
        .map_err(|error| IssueError::Parse(format!("{path}: {error}")))?;
    // The structured subtask checklist state, derived from the body's
    // `## Subtasks` section at read time (the archive record's view;
    // the body stays the live source of truth).
    let subtasks = crate::subtask::subtasks(&body)
        .unwrap_or_default()
        .into_iter()
        .map(|item| SubtaskEntry {
            text: item.text,
            done: item.done,
        })
        .collect();

    // Derive slug from the filename: strip the ID prefix, leaving the slug
    // (e.g., "NASK-ab12cd-fix-bug" → "fix-bug"); a stem without a slug
    // suffix yields no slug.
    let slug = {
        let stem = Path::new(path)
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or("");
        let id_prefix = format!("{id}-");
        stem.strip_prefix(&id_prefix).unwrap_or("").to_string()
    };

    let linked_commits =
        parse_linked_commits(&yaml).map_err(|e| IssueError::Parse(format!("{path}: {e}")))?;

    Ok(Issue {
        id,
        title,
        r#type: issue_type,
        parent,
        project,
        status,
        priority,
        labels,
        created_at,
        updated_at,
        body,
        history,
        subtasks,
        related_issues,
        supersedes,
        superseded_by,
        blocked_by,
        blocks,
        comments,
        slug,
        linked_commits,
        extra: capture_extra_keys(&yaml),
    })
}

/// Capture the hand-added frontmatter keys of an issue:
/// every string key that is neither a struct field nor in
/// [`RESERVED_ISSUE_KEYS`], in encounter order (the `Mapping` is
/// insertion-ordered). Non-string keys are excluded — they stay dropped
/// as before the passthrough existed (`frontmatter_lints` already flags
/// `NonStringKey`), and a YAML mapping with non-string keys cannot be
/// re-emitted in the canonical string-keyed frontmatter.
fn capture_extra_keys(yaml: &Mapping) -> Mapping {
    yaml.iter()
        .filter(|(key, _)| {
            matches!(key, Value::String(s) if !RESERVED_ISSUE_KEYS.contains(&s.as_str()))
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Normalize a user-supplied issue body at create time:
/// when the body starts with a `## Description` heading (matched
/// case-insensitively, the same case policy the parse-side container
/// lookup applies), drop the heading and the blank lines around it — the
/// render always prepends `## Description\n\n`, so a body that carries the
/// heading would render two headings (MD024 duplicate heading, lint-dirty
/// by construction). A body that does not start with the heading line
/// passes through unchanged.
fn strip_leading_description_heading(body: &str) -> String {
    let body = body.trim_start_matches('\n');
    let Some(first_line_end) = body.find('\n') else {
        return if body.trim_end().eq_ignore_ascii_case("## Description") {
            String::new()
        } else {
            body.to_string()
        };
    };
    let first_line = &body[..first_line_end];
    if !first_line.trim_end().eq_ignore_ascii_case("## Description") {
        return body.to_string();
    }
    // The heading line and the blank lines after it are consumed; the
    // canonical render emits exactly `## Description\n\n<body>`.
    body[first_line_end..].trim_start_matches('\n').to_string()
}

/// Render an issue to canonical Markdown.
#[must_use]
pub fn render_issue(issue: &Issue) -> String {
    render_document(issue)
}

/// Validate a close reason: non-empty and a single line. Line breaks are
/// rejected because the History renderer emits one `- ` list item per
/// action and the parser accepts only `- ` items — a raw line break
/// would render an entry the materialized issue cannot parse.
fn validate_close_reason(reason: &str) -> Result<(), IssueError> {
    if reason.trim().is_empty() {
        return Err(IssueError::EmptyReason);
    }
    crate::line_safety::validate_single_line("close reason", reason)?;
    Ok(())
}

impl Issue {
    /// The current SHA-256 version token of this issue: the hash of the
    /// canonical rendered markdown (parity with [`crate::doc::Doc::version`]).
    /// The caller of a mutating tool MUST supply the issue's current
    /// version token; the [`write_issue_checked`] seam validates the
    /// token against the just-read snapshot before any byte on disk is
    /// touched.
    #[must_use]
    pub fn version(&self) -> String {
        crate::edit_batch::version_for(&render_issue(self))
    }

    /// Transition to `status`, enforced by `machine` when it has an FSM
    /// configured. A same-status set is a no-op (no history entry); any
    /// real transition appends a history entry and bumps `updated_at`.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] when the machine rejects
    /// the transition or the issue is closed and `status` is not `Closed`.
    pub fn set_status_checked(
        &mut self,
        status: IssueStatus,
        now: &str,
        machine: &crate::workflow::StatusMachine,
    ) -> Result<(), IssueError> {
        machine.can_transition(self.status, status)?;
        self.set_status(status, now)
    }

    /// Close the issue, gated by `machine` when it has an FSM configured
    /// (under the default rules only `integrate` and `deferred` may close).
    /// Input validation (empty reason, line breaks) wins over the state
    /// machine, so a bad argument is reported as such. The dependency
    /// close guard is applied by the caller seam
    /// ([`crate::close_guard::close_issue`]) — every explicit close
    /// routes through it.
    ///
    /// # Errors
    ///
    /// [`IssueError::EmptyReason`] when `reason` is empty;
    /// [`IssueError::LineBreak`] when `reason` carries a line break;
    /// [`IssueError::InvalidStatusTransition`]
    /// when the machine rejects closing or the issue is already closed;
    /// [`IssueError::UncheckedSubtasks`] when unchecked `## Subtasks`
    /// remain and `force` is false (close guard-rail).
    pub fn close_checked(
        &mut self,
        reason: &str,
        now: &str,
        machine: &crate::workflow::StatusMachine,
        force: bool,
    ) -> Result<(), IssueError> {
        validate_close_reason(reason)?;
        machine.can_close(self.status)?;
        self.close(reason, now, force)
    }

    /// Transition to `status`. Any transition is allowed except leaving
    /// `closed` (reopen first). Setting the current status again is a
    /// no-op: no history entry, no `updated_at` bump. Otherwise appends a
    /// history entry and bumps `updated_at`.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] when the issue is closed and
    /// `status` is not `Closed`.
    pub fn set_status(&mut self, status: IssueStatus, now: &str) -> Result<(), IssueError> {
        if self.status == IssueStatus::Closed && status != IssueStatus::Closed {
            return Err(IssueError::InvalidStatusTransition(
                "closed issues can only be reopened (use reopen())".to_string(),
            ));
        }
        if status == self.status {
            // Same-status set is a no-op: nothing changed, so record
            // nothing (post-review A2).
            return Ok(());
        }
        let old = self.status;
        self.status = status;
        self.record_change(now, &format!("status: {old} -> {status}"));
        Ok(())
    }

    /// Set the priority. Appends a history entry and bumps `updated_at`.
    pub fn set_priority(&mut self, priority: Priority, now: &str) {
        let old = self.priority;
        self.priority = priority;
        self.record_change(now, &format!("priority: {old} -> {priority}"));
    }

    /// Change the issue's type, re-validating the current status against
    /// the target type's machine (Jira's "move" pattern): when the status
    /// is not reachable in the new type's machine, the change is rejected
    /// with the allowed targets (the new type's `initial` + `sequence`).
    /// The hierarchy is re-validated too: changing to a leaf type while
    /// the issue still has `child_count` children is rejected (leaf types
    /// are child-only). A same-type set is a no-op (no history entry).
    ///
    /// # Errors
    ///
    /// - [`IssueError::UnknownType`] when `new_type` is not configured.
    /// - [`IssueError::TypeChange`] when the current status is not
    ///   reachable in the new type's machine, or when `new_type` is a
    ///   leaf type and the issue has `child_count > 0` children.
    pub fn set_type_checked(
        &mut self,
        new_type: &str,
        now: &str,
        machine: &crate::workflow::TypeMachine,
        child_count: usize,
    ) -> Result<(), IssueError> {
        let config = machine.machine_for(new_type)?;
        if config.leaf && child_count > 0 {
            return Err(IssueError::TypeChange(format!(
                "cannot change type to {new_type}: issue has {child_count} child(ren)"
            )));
        }
        if !config.status_is_reachable(self.status) {
            let mut allowed: Vec<String> = vec![config.initial.to_string()];
            allowed.extend(config.sequence.iter().map(ToString::to_string));
            allowed.sort();
            allowed.dedup();
            return Err(IssueError::TypeChange(format!(
                "status '{}' is not reachable in type '{new_type}' (initial: {}; allowed targets: {})",
                self.status,
                config.initial,
                allowed.join(", ")
            )));
        }
        if self.r#type == new_type {
            // Same-type set is a no-op: nothing changed, so record nothing.
            return Ok(());
        }
        let old = std::mem::replace(&mut self.r#type, new_type.to_string());
        self.record_change(now, &format!("type: {old} -> {new_type}"));
        Ok(())
    }

    /// Add a label. Adding an existing label is a no-op. Appends a history
    /// entry and bumps `updated_at` when something changed.
    ///
    /// # Errors
    ///
    /// [`IssueError::LineBreak`] when the label carries a line break — the
    /// refusal runs before any mutation.
    pub fn add_label(&mut self, label: &str, now: &str) -> Result<(), IssueError> {
        crate::line_safety::validate_single_line("label", label)?;
        if !self.labels.iter().any(|l| l == label) {
            self.labels.push(label.to_string());
            self.record_change(now, &format!("label: +{label}"));
        }
        Ok(())
    }

    /// Remove a label. Removing a missing label is a loud error. Appends a
    /// history entry and bumps `updated_at` when something changed.
    ///
    /// # Errors
    ///
    /// [`IssueError::LineBreak`] when the label carries a line break — the
    /// refusal runs before any mutation; [`IssueError::UnknownLabel`] when
    /// the issue does not carry the label.
    pub fn remove_label(&mut self, label: &str, now: &str) -> Result<(), IssueError> {
        crate::line_safety::validate_single_line("label", label)?;
        match self.labels.iter().position(|l| l == label) {
            Some(idx) => {
                self.labels.remove(idx);
                self.record_change(now, &format!("label: -{label}"));
                Ok(())
            }
            // Removing a label the issue does not carry is a
            // loud error naming the missing label — never a silent no-op.
            None => Err(IssueError::UnknownLabel {
                label: label.to_string(),
                present: if self.labels.is_empty() {
                    "(none)".to_string()
                } else {
                    self.labels.join(", ")
                },
            }),
        }
    }

    /// Close the issue, recording `closed: <reason>` in the history.
    /// The reason must be a single line. Unchecked `## Subtasks` items
    /// block the close unless `force` is true (guard-rail; no auto-close
    /// ever happens). The dependency close guard is applied by the caller
    /// seam ([`crate::close_guard::close_issue`]).
    ///
    /// # Errors
    ///
    /// [`IssueError::EmptyReason`] when `reason` is empty or whitespace;
    /// [`IssueError::LineBreak`] when `reason` carries a line break;
    /// [`IssueError::InvalidStatusTransition`] when the issue is already
    /// closed; [`IssueError::UncheckedSubtasks`] when unchecked subtasks
    /// remain and `force` is false.
    pub fn close(&mut self, reason: &str, now: &str, force: bool) -> Result<(), IssueError> {
        validate_close_reason(reason)?;
        if self.status == IssueStatus::Closed {
            return Err(IssueError::InvalidStatusTransition(
                "issue is already closed".to_string(),
            ));
        }
        if !force {
            let unchecked = crate::subtask::unchecked_in_body(&self.body);
            if unchecked > 0 {
                return Err(IssueError::UncheckedSubtasks(unchecked));
            }
        }
        self.status = IssueStatus::Closed;
        self.record_change(now, &format!("closed: {reason}"));
        Ok(())
    }

    /// Reopen a closed issue (back to `open`).
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] when the issue is not closed.
    pub fn reopen(&mut self, now: &str) -> Result<(), IssueError> {
        if self.status != IssueStatus::Closed {
            return Err(IssueError::InvalidStatusTransition(
                "only closed issues can be reopened".to_string(),
            ));
        }
        self.status = IssueStatus::Open;
        self.record_change(now, "status: closed -> open");
        Ok(())
    }

    /// Replace the full `## Description` body — a
    /// whole-container write that destroys every sibling section inside
    /// the container, so it is refused unless `allow_replace` confirms
    /// the intent (the dedicated opt-in; `force` is the close
    /// guard-rail's bypass and a separate axis). The same normalization
    /// as create: a caller-supplied leading `## Description` heading is
    /// stripped (the render always emits the canonical container, so a
    /// body carrying the heading would render twice — MD024). An
    /// identical body is a no-op (no history entry, no `updated_at`
    /// bump). Any other body records `body: updated` and bumps
    /// `updated_at`. Frontmatter fields (`id`, `type`, `status`,
    /// `priority`, `labels`, …) are untouched — the render derives them
    /// from the struct, and this setter touches only `body`.
    ///
    /// # Errors
    ///
    /// [`IssueError::BodyReplaceNotAllowed`] when `allow_replace` is
    /// false.
    pub fn set_body(
        &mut self,
        body: &str,
        now: &str,
        allow_replace: bool,
    ) -> Result<(), IssueError> {
        if !allow_replace {
            return Err(IssueError::BodyReplaceNotAllowed);
        }
        let normalized = strip_leading_description_heading(body);
        if normalized == self.body {
            return Ok(());
        }
        self.body = normalized;
        self.record_change(now, "body: updated");
        Ok(())
    }

    /// Append a comment (or, with `reply_to`, a reply nested under an
    /// existing top-level comment) to the issue's `## Comments` section,
    /// reusing the doc-comment machinery ([`crate::comment::comment_add`]
    /// — the same id scheme `c1…` / `c1-r1…`, one level deep, loud errors
    /// on malformed sections). Records `comment added: <id>` in the
    /// history and bumps `updated_at`; the comments section is covered by
    /// the next canonical render.
    ///
    /// # Errors
    ///
    /// The [`crate::comment::CommentError`]s of `comment_add` (`EmptyBody`,
    /// `Malformed`, `ReplyNotFound`, `NestedReply`).
    pub fn add_comment(
        &mut self,
        body: &str,
        author: &str,
        at: &str,
        reply_to: Option<&str>,
    ) -> Result<crate::comment::DocComment, crate::comment::CommentError> {
        // Drive comment_add with a synthetic section-only body so the id
        // assignment, nesting, and malformed-section handling stay in one
        // place; the canonical block is then parsed back into the struct.
        let section = if self.comments.is_empty() {
            String::from("## Comments\n")
        } else {
            format!(
                "## Comments\n\n{}",
                crate::comment::render_block(&self.comments)
            )
        };
        let change = crate::comment::comment_add(&section, body, author, at, reply_to)?;
        self.comments = crate::comment::comments(&change.text)?;
        self.record_change(at, &format!("comment added: {}", change.comment.id));
        Ok(change.comment)
    }

    /// Replace the body of an existing comment (top-level or, by its own
    /// id, a reply) in the issue's `## Comments` section, reusing the
    /// doc-comment machinery ([`crate::comment::comment_update`] — the
    /// comment's id, author, and creation time are preserved). Records
    /// `comment updated: <id>` in the history and bumps `updated_at`.
    ///
    /// # Errors
    ///
    /// The [`crate::comment::CommentError`]s of `comment_update`
    /// (`EmptyBody`, `Malformed`, `CommentNotFound`).
    pub fn update_comment(
        &mut self,
        comment_id: &str,
        body: &str,
        at: &str,
    ) -> Result<crate::comment::DocComment, crate::comment::CommentError> {
        let section = if self.comments.is_empty() {
            String::from("## Comments\n")
        } else {
            format!(
                "## Comments\n\n{}",
                crate::comment::render_block(&self.comments)
            )
        };
        let change = crate::comment::comment_update(&section, comment_id, body)?;
        self.comments = crate::comment::comments(&change.text)?;
        self.record_change(at, &format!("comment updated: {}", change.comment.id));
        Ok(change.comment)
    }

    /// Apply a mutation: bump `updated_at` and append a history entry.
    /// Shared with [`crate::subtask`] so subtask toggles record through
    /// the same pipeline. An identical last entry — the same-second
    /// duplicate-write signature — is skipped:
    /// write canonical, read both.
    pub(crate) fn record_change(&mut self, now: &str, action: &str) {
        self.updated_at = now.to_string();
        let entry = format!("{now} {action}");
        if self.history.last().is_none_or(|last| *last != entry) {
            self.history.push(entry);
        }
    }
}

/// The issue's frontmatter mapping exactly as [`render_document`] emits
/// it, in render order. The create path's render gate compares the
/// re-parsed render against this mapping, so the construction and the
/// comparison share ONE source and can never drift apart.
fn issue_frontmatter(issue: &Issue) -> serde_yaml::Mapping {
    let mut fm = serde_yaml::Mapping::new();
    fm.insert(
        Value::String("id".to_string()),
        Value::String(issue.id.clone()),
    );
    fm.insert(
        Value::String("title".to_string()),
        Value::String(issue.title.clone()),
    );
    fm.insert(
        Value::String("type".to_string()),
        Value::String(issue.r#type.clone()),
    );
    if let Some(parent) = &issue.parent {
        fm.insert(
            Value::String("parent".to_string()),
            Value::String(parent.clone()),
        );
    }
    if let Some(project) = &issue.project
        && !project.is_empty()
    {
        fm.insert(
            Value::String("project".to_string()),
            Value::String(project.clone()),
        );
    }
    fm.insert(
        Value::String("status".to_string()),
        Value::String(issue.status.to_string()),
    );
    fm.insert(
        Value::String("priority".to_string()),
        Value::String(issue.priority.to_string()),
    );
    let labels: Vec<Value> = issue
        .labels
        .iter()
        .map(|l| Value::String(l.clone()))
        .collect();
    fm.insert(Value::String("labels".to_string()), Value::Sequence(labels));
    fm.insert(
        Value::String("created_at".to_string()),
        Value::String(issue.created_at.clone()),
    );
    fm.insert(
        Value::String("updated_at".to_string()),
        Value::String(issue.updated_at.clone()),
    );
    for (key, values) in [
        ("related_issues", &issue.related_issues),
        ("supersedes", &issue.supersedes),
        ("superseded_by", &issue.superseded_by),
        ("blocked_by", &issue.blocked_by),
        ("blocks", &issue.blocks),
    ] {
        if !values.is_empty() {
            let seq: Vec<Value> = values.iter().map(|v| Value::String(v.clone())).collect();
            fm.insert(Value::String(key.to_string()), Value::Sequence(seq));
        }
    }
    if let Some(commits) = &issue.linked_commits
        && !commits.is_empty()
    {
        let seq: Vec<Value> = commits
            .iter()
            .map(|c| {
                let mut map = serde_yaml::Mapping::new();
                map.insert(
                    Value::String("sha".to_string()),
                    Value::String(c.sha.clone()),
                );
                map.insert(
                    Value::String("subject".to_string()),
                    Value::String(c.subject.clone()),
                );
                map.insert(
                    Value::String("date".to_string()),
                    Value::String(c.date.clone()),
                );
                Value::Mapping(map)
            })
            .collect();
        fm.insert(
            Value::String("linked_commits".to_string()),
            Value::Sequence(seq),
        );
    }
    // Hand-added keys are re-emitted AFTER the known keys:
    // insertion order is preserved and the known-key order is unchanged
    // from the pre-passthrough render. The keys cannot collide with the
    // known set — parse excludes every reserved key from `extra`.
    for (key, value) in &issue.extra {
        fm.insert(key.clone(), value.clone());
    }
    fm
}

/// Render the full document.
fn render_document(issue: &Issue) -> String {
    let fm = issue_frontmatter(issue);
    // Serializing a `Value` mapping cannot fail; fall back defensively.
    let frontmatter = crate::parse::render_canonical_frontmatter(&fm);

    let mut out = String::from("---\n");
    out.push_str(&frontmatter);
    out.push_str("---\n\n");
    // The `## Description` container is content-owned — an EMPTY body
    // renders no heading (no empty container with blank runs), a
    // non-empty body
    // sits directly inside `## Description\n\n`. The parser reads both
    // shapes (write canonical, read both).
    let normalized_body = strip_leading_description_heading(&issue.body)
        .trim()
        .to_string();
    if normalized_body.is_empty() {
        out.push_str("## History");
    } else {
        out.push_str("## Description\n\n");
        out.push_str(&normalized_body);
        out.push_str("\n\n## History");
    }
    // The bullets sit one blank line below the heading — the same shape
    // the doc templates and the Description/Comments/Subtasks sections
    // use (MD032 blank-lines-around-lists must pass on tool-written
    // issues). An issue with no history renders the bare heading,
    // byte-identical to the empty-history form.
    if issue.history.is_empty() {
        out.push('\n');
    } else {
        out.push_str("\n\n");
        for entry in &issue.history {
            out.push_str("- ");
            out.push_str(entry.trim_end());
            out.push('\n');
        }
    }
    if !issue.comments.is_empty() {
        out.push_str("\n## Comments\n\n");
        out.push_str(&crate::comment::render_block(&issue.comments));
    }
    // The managed tail folds as `<details>` blocks. The raw
    // sections above are the logical body; the fold wraps non-empty
    // History and Comments with a count + do-not-edit summary. Related
    // and Subtasks stay unwrapped; a standalone empty History stays bare
    // for byte stability, while an empty History before non-empty Comments
    // remains folded to preserve canonical managed-tail order.
    crate::fold::fold_managed_tail(&out)
}

/// Split a document into `(frontmatter, rest)`: the leading frontmatter
/// block and everything after it. Delegates to the canonical
/// BOM/CRLF-aware raw splitter ([`crate::parse::split_frontmatter_raw`])
/// — the naive `---\n` copy rejected a BOM-prefixed or CRLF
/// issue file (and a `...`-closed block) as "missing frontmatter", so
/// issue hydration diverged from the parser's view of the same bytes.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let (frontmatter, end) = crate::parse::split_frontmatter_raw(text).ok()?;
    Some((frontmatter?, &text[end..]))
}

/// Required string frontmatter field.
fn string_field(
    yaml: &serde_yaml::Mapping,
    path: &str,
    key: &'static str,
) -> Result<String, IssueError> {
    let value = yaml
        .get(Value::String(key.to_string()))
        .ok_or(IssueError::MissingField(key))?;
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| IssueError::Parse(format!("{path}: '{key}' must be a string")))
}

/// Parse the optional `linked_commits` frontmatter field (list of
/// `{sha, subject, date}` maps) captured at close time for archive
/// portability. Returns `None` when absent and `Some(vec![])` when
/// empty (the serde default); errors when any entry is malformed.
fn parse_linked_commits(
    yaml: &serde_yaml::Mapping,
) -> Result<Option<Vec<crate::git_links::LinkedCommit>>, IssueError> {
    use serde_yaml::Value;

    let Some(raw) = yaml.get(Value::String("linked_commits".to_string())) else {
        return Ok(None);
    };

    let commits: Vec<crate::git_links::LinkedCommit> = serde_yaml::from_value(raw.clone())
        .map_err(|e| IssueError::Parse(format!("invalid linked_commits: {e}")))?;
    if commits.is_empty() {
        Ok(None)
    } else {
        Ok(Some(commits))
    }
}

/// `status` frontmatter field as [`IssueStatus`].
fn status_field(yaml: &serde_yaml::Mapping, path: &str) -> Result<IssueStatus, IssueError> {
    let value = yaml
        .get(Value::String("status".to_string()))
        .ok_or(IssueError::MissingField("status"))?;
    serde_yaml::from_value::<IssueStatus>(value.clone())
        .map_err(|e| IssueError::Parse(format!("{path}: invalid status: {e}")))
}

/// `priority` frontmatter field as [`Priority`]. An absent field is the
/// unassigned state; a non-string value or a string outside the set is
/// a loud parse error naming the file.
fn priority_field(yaml: &serde_yaml::Mapping, path: &str) -> Result<Priority, IssueError> {
    let Some(value) = yaml.get(Value::String("priority".to_string())) else {
        return Ok(Priority::PriorityUnassigned);
    };
    let Some(text) = value.as_str() else {
        return Err(IssueError::Parse(format!(
            "{path}: priority must be one of High, Medium, Low, PriorityUnassigned"
        )));
    };
    text.parse::<Priority>()
        .map_err(|error| IssueError::Parse(format!("{path}: {error}")))
}

/// `labels` frontmatter field as a list of strings (absent or null → empty).
fn labels_field(yaml: &serde_yaml::Mapping, path: &str) -> Result<Vec<String>, IssueError> {
    string_list_field(yaml, path, "labels")
}

/// A frontmatter field as a list of strings (absent or null → empty).
/// Backs `labels` and the ID-based link fields (`related_issues`,
/// `supersedes`, `superseded_by`).
fn string_list_field(
    yaml: &serde_yaml::Mapping,
    path: &str,
    key: &str,
) -> Result<Vec<String>, IssueError> {
    match yaml.get(Value::String(key.to_string())) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Sequence(seq)) => seq
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| IssueError::Parse(format!("{path}: {key} must be strings")))
            })
            .collect(),
        Some(_) => Err(IssueError::Parse(format!(
            "{path}: {key} must be a list of strings"
        ))),
    }
}

/// The loud refusal for a wrapper-shaped line the managed folds do not own:
/// the next canonical render has no slot for it.
fn stray_wrapper(path: &str, section: &str) -> IssueError {
    IssueError::Parse(format!(
        "{path}: '## {section}' carries a stray wrapper line; only its folded block's own wrapper is allowed here"
    ))
}

/// The loud refusal for content the model has no slot for: a region beyond
/// the managed tail that the render does not re-emit. The region is named by
/// its first level-2+ heading, or as prose.
fn unread_after_tail(path: &str, region: &str) -> IssueError {
    let offender = crate::parse::flat_headings(region)
        .into_iter()
        .find(|heading| heading.level >= 2)
        .map_or_else(
            || "prose".to_string(),
            |heading| format!("'## {}'", heading.title),
        );
    IssueError::Parse(format!(
        "{path}: {offender} follows the managed tail; '## History' must be the last section (only '## Comments' may follow)"
    ))
}

/// The managed tail's `(start, end)` byte range in `rest`.
///
/// The tail owns exactly the sections the fold logic owns — `## History`
/// and `## Comments` ([`crate::fold::folded_managed_sections`]). A folded
/// `## Related` / `## Subtasks` block is body content, not a tail
/// boundary: the issue render emits no fold for those sections, so a
/// boundary there would exclude the block from the description region and
/// drop it on the next write.
///
/// The tail begins at the FIRST of the folded tail block's opener and the
/// bare `## History` heading — the minimum, not the folded tail
/// unconditionally: a bare `## History` above a folded `## Comments`
/// block would otherwise fall inside the description region and the next
/// render would emit the section a second time. It ends past the tail's
/// last section, with every folded tail block's end folded in (a block's
/// closer sits beyond its inner heading's section range), so the returned
/// end is the tail's last byte.
///
/// The `## Comments` end is the shared v2 span end
/// ([`crate::comment::comments_span`] — the first managed-titled level-2
/// heading after the section, or the body end), mirroring
/// [`crate::fold::section_content_end`]: a legal level-1/2 heading line in
/// a comment body closes the heading-tree section range but never the
/// section, so the tree range would read the rest of the thread as
/// content beyond the tail. A span that does not start at the located
/// heading (a `### Comments` shape the span does not own) falls back to
/// the tree range.
fn managed_tail_bounds(
    rest: &str,
    history: Option<&crate::parse::Heading>,
    comments: Option<&crate::parse::Heading>,
) -> (usize, usize) {
    let folded = crate::fold::folded_managed_sections(rest);
    let folded_start = folded.first().map(|block| block.start);
    let start = match (folded_start, history.map(|heading| heading.start)) {
        (Some(folded), Some(history)) => folded.min(history),
        (folded, history) => folded.or(history).unwrap_or(rest.len()),
    };
    let sections_end = match (history, comments) {
        (_, Some(comments)) => crate::comment::comments_span(rest)
            .filter(|(start, _)| *start == comments.start)
            .map_or(comments.end, |(_, end)| end),
        (Some(history), None) => history.end,
        (None, None) => rest.len(),
    };
    let end = folded
        .iter()
        .map(|block| block.end)
        .chain(std::iter::once(sections_end))
        .max()
        .unwrap_or(rest.len());
    (start, end)
}

/// Refuse content beyond the managed tail that the render has no slot for.
///
/// The `## Description` container is the exception: the render emits it first,
/// so a container placed below the tail is read and repositioned above.
/// Everything else beyond the tail is read by no region and re-emitted
/// nowhere — a loud parse error rather than a silent drop.
fn check_tail_placement(
    path: &str,
    rest: &str,
    body: &str,
    desc_after_tail: Option<&crate::parse::Heading>,
    tail_end: usize,
) -> Result<(), IssueError> {
    match desc_after_tail {
        Some(heading) => {
            if heading.start < tail_end {
                return Err(IssueError::Parse(format!(
                    "{path}: '## Description' sits inside the managed tail; '## History' must be the last section"
                )));
            }
            if !rest[tail_end..heading.start].trim().is_empty() {
                return Err(unread_after_tail(path, &rest[tail_end..heading.start]));
            }
            // The repositioned description is body content, so it may carry no
            // managed tail of its own: the render would fold or duplicate it.
            if crate::parse::flat_headings(body)
                .iter()
                .any(|heading| heading.level >= 2 && heading.title == "History")
            {
                return Err(unread_after_tail(path, body));
            }
        }
        None => {
            if !rest[tail_end..].trim().is_empty() {
                return Err(unread_after_tail(path, &rest[tail_end..]));
            }
        }
    }
    Ok(())
}

/// Refuse content in the `## Comments` section that the comment reader does
/// not consume. The legacy section carries one fenced YAML block — the reader
/// takes the first fence and the render re-emits only the parsed list — so any
/// other line sits outside the model and the next canonical write would
/// drop it in silence. A loud parse error instead (the malformed-section
/// contract, matching the History entry check). Blank lines and the managed
/// fold's own structural wrapper lines may surround the block; every other
/// wrapper-shaped line is a stray, refused the same way (the
/// next render would drop it). Canonical (v2) sections are fully modelled
/// by the reader, so this check guards the legacy shape only; tail
/// completeness for both shapes is [`check_tail_consumed`].
fn check_comments_section(
    path: &str,
    rest: &str,
    heading: &crate::parse::Heading,
) -> Result<(), IssueError> {
    let section = &rest[heading.start..heading.end];
    let content = section.split_once('\n').map_or("", |(_, content)| content);
    // A canonical section is fully modelled by the reader: a `yaml` fence
    // inside a comment body is ordinary content, so the scan below judges
    // the retired fenced-block shape only.
    if crate::comment::is_canonical_section(content) {
        return Ok(());
    }
    // A section without the reader's fenced block is refused by the reader
    // itself (`Malformed`, naming the missing block) — defer to it.
    if crate::comment::yaml_fence(content).is_none() {
        return Ok(());
    }
    let allowed = crate::fold::managed_wrapper_ranges(rest, (heading.start, heading.end), None);
    let mut fence: Option<&str> = None;
    let mut seen_fence = false;
    let mut violation: Option<IssueError> = None;
    let mut offset = 0usize;
    for (index, raw) in section.split('\n').enumerate() {
        let line_start = heading.start + offset;
        offset += raw.len() + 1;
        if index == 0 {
            continue; // the heading line itself
        }
        let line = raw.trim_end();
        if let Some(marker) = fence {
            if line.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if crate::fold::is_folded_wrapper(line) {
            if crate::fold::wrapper_allowed(&allowed, line_start, raw.len()) {
                continue;
            }
            violation = Some(stray_wrapper(path, "Comments"));
            break;
        }
        match ["```", "~~~"]
            .into_iter()
            .find(|marker| line.starts_with(marker))
        {
            Some(marker)
                if !seen_fence && line[marker.len()..].trim_start().starts_with("yaml") =>
            {
                fence = Some(marker);
                seen_fence = true;
            }
            _ => {
                violation = Some(IssueError::Parse(format!(
                    "{path}: '## Comments' accepts only its comment elements — ### comment-<id> headings, attribution lines, and bodies — or its legacy yaml block; move other content into '## Description'"
                )));
                break;
            }
        }
    }
    let Some(error) = violation else {
        return Ok(());
    };
    // A block that does not parse is the reader's diagnostic to give (it
    // names the YAML problem); the section check judges only the shapes the
    // reader accepts, so the more specific message always wins.
    if crate::comment::comments(section).is_err() {
        return Ok(());
    }
    Err(error)
}

/// Refuse content inside the managed tail that no region consumes.
///
/// The tail is read by exactly three regions — the History slice, the
/// `## Comments` span, and the managed folds' own structural wrapper
/// lines — so any other line has no slot and the next canonical write
/// would drop it in silence. The loud refusal also covers the truncating
/// shape: a comment body line the heading model reads as a level-2
/// managed-titled heading ends the section there, and everything behind
/// it falls outside every region.
fn check_tail_consumed(
    path: &str,
    rest: &str,
    history: Option<&crate::parse::Heading>,
    comments: Option<&crate::parse::Heading>,
    tail: (usize, usize),
) -> Result<(), IssueError> {
    let (tail_start, tail_end) = tail;
    if tail_end <= tail_start || tail_end > rest.len() {
        return Ok(());
    }
    // The reader-consumed ranges: the History slice and, when the located
    // heading owns it, the shared comments span (the tree-range fallback
    // mirrors `managed_tail_bounds`).
    let comments_end = comments.map(|heading| {
        crate::comment::comments_span(rest)
            .filter(|(start, _)| *start == heading.start)
            .map_or(heading.end, |(_, end)| end)
    });
    let consumed = [
        history.map_or((tail_end, tail_end), |heading| (heading.start, heading.end)),
        comments.map_or((tail_end, tail_end), |heading| {
            (heading.start, comments_end.unwrap_or(heading.end))
        }),
    ];
    // The managed folds' own structural lines in the tail: each block's
    // opener and closer, as `managed_wrapper_ranges` yields them for the
    // section (or the following section's opener) it wraps.
    let mut allowed: Vec<(usize, usize)> = Vec::new();
    if let Some(heading) = history {
        allowed.extend(crate::fold::managed_wrapper_ranges(
            rest,
            (heading.start, heading.end),
            Some((heading.start, heading.end)),
        ));
        if let Some(candidate) = comments {
            allowed.extend(crate::fold::managed_wrapper_ranges(
                rest,
                (heading.start, heading.end),
                Some((candidate.start, candidate.end)),
            ));
        }
    }
    if let Some(heading) = comments {
        allowed.extend(crate::fold::managed_wrapper_ranges(
            rest,
            (heading.start, heading.end),
            None,
        ));
    }

    let mut offset = 0usize;
    for raw in rest[tail_start..tail_end].split('\n') {
        let line_start = tail_start + offset;
        offset += raw.len() + 1;
        let line = raw.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if consumed
            .iter()
            .any(|(start, end)| *start <= line_start && line_start < *end)
        {
            continue;
        }
        if crate::fold::is_folded_wrapper(line)
            && crate::fold::wrapper_allowed(&allowed, line_start, raw.len())
        {
            continue;
        }
        let offender = line_snippet(line);
        if comments_end.is_some_and(|end| line_start == end) {
            return Err(IssueError::Parse(format!(
                "{path}: '{offender}' ends the '## Comments' section; the content behind it is \
                 read by nothing and the next write would drop it — a comment body cannot \
                 carry a section heading"
            )));
        }
        return Err(IssueError::Parse(format!(
            "{path}: '{offender}' sits inside the managed tail outside '## History' and \
             '## Comments'; the next write would drop it — move the content into \
             '## Description'"
        )));
    }
    Ok(())
}

/// A single line rendered for a refusal message: trimmed, capped at a
/// readable length.
fn line_snippet(line: &str) -> String {
    let mut snippet: String = line.chars().take(72).collect();
    if line.chars().count() > 72 {
        snippet.push('…');
    }
    snippet
}

/// Split the document body into `(description, history, comments_rest)`.
/// `comments_rest` is the slice of `rest` starting at the `## History`
/// heading (the threaded `## Comments` section lives after it), or empty
/// when the section is absent — a stray `Comments` heading inside the
/// description can never be picked up as the comments section.
///
/// The description is the whole region before the managed tail, not just
/// the text below the `## Description` heading: content between the
/// frontmatter and that heading is body content too, so it folds in ahead
/// of the description (write canonical, read both). Keeping it outside the
/// model silently discarded hand-written prose on the next render.
///
/// The canonical writer folds the managed tail into `<details>` blocks,
/// so the `## History` heading may sit *inside* a
/// block. The description boundary is then the folded block's `<details>`
/// opener (or the bare `## History` heading); the history bullets are
/// collected from inside the block (or the bare section), and
/// `comments_rest` starts at the inner `## History` heading so the
/// threaded `## Comments` fence inside its own block is still found.
///
/// A hand-written file may place the `## Description` container below the
/// managed tail, and may carry content beyond it. The container is read
/// wherever it sits and repositioned under the heading (the render emits it
/// first); content beyond the tail that the render has no slot for is a loud
/// parse error, never a silent drop.
fn body_and_history<'a>(
    path: &str,
    rest: &'a str,
) -> Result<(String, Vec<String>, &'a str), IssueError> {
    let rest = rest.strip_prefix('\n').unwrap_or(rest);

    let headings = crate::parse::flat_headings(rest);
    // The canonical empty-body shape omits the
    // `## Description` heading entirely — the parser reads both shapes
    // (write canonical, read both). The heading comes from the same
    // fence-aware scan the managed-tail sections use, so a
    // `## Description` line quoted inside a fenced block is content, not
    // the body start. The container is exactly level 2 — the level the
    // render emits and the create-time normalizer matches — and its title
    // folds case-insensitively, so a `## description` hand-written heading
    // is the same container (the two lookups share one case policy); a
    // deeper heading with the same title is body content, and matching it
    // would drop the prose above it. Without the heading the description is
    // everything before the managed tail (empty for the canonical shape;
    // prose in a hand-written file canonicalizes on the next render).
    let desc_heading = headings
        .iter()
        .find(|heading| heading.level == 2 && heading.title.eq_ignore_ascii_case("Description"));
    let desc_start = desc_heading.map_or(0, |heading| {
        rest[heading.start..]
            .find('\n')
            .map_or(rest.len(), |offset| heading.start + offset + 1)
    });
    // The `## History` heading is both the bare managed-tail boundary and
    // the source of the history bullets — one lookup, so the boundary and
    // the located section can never disagree. The folded block's inner
    // heading is found the same way.
    let history_heading = headings
        .iter()
        .find(|heading| heading.level >= 2 && heading.title == "History");
    let history_start = history_heading.map(|heading| heading.start);
    let comments_heading = headings
        .iter()
        .find(|heading| heading.level >= 2 && heading.title == "Comments");
    let comments_start = comments_heading.map(|heading| heading.start);
    if comments_start.is_some_and(|comments| history_start.is_none_or(|history| comments < history))
    {
        return Err(IssueError::Parse(format!(
            "{path}: '## Comments' must follow '## History'"
        )));
    }

    // The description ends at the first managed-tail boundary: the folded
    // tail scanner's blocks (`## History` / `## Comments` only — the
    // sections the fold logic owns) and the bare `## History` heading. The
    // entire opener, summary, and block body of a folded tail stay outside
    // the editable description, while a folded `## Related`/`## Subtasks`
    // block stays inside it — the issue render emits no fold for those
    // sections, so a boundary there would drop the block on the next
    // write. A bare tail ends at the `## History` heading from the same
    // fence-aware scan the section matcher uses — a heading quoted inside
    // a fenced block is content, not a boundary. `## Comments` is only a
    // valid tail boundary after History; keeping it in the description
    // lets the misplaced-section check below reject a hand-written
    // Comments heading that appears before the managed tail.
    let (body_end, tail_end) = managed_tail_bounds(rest, history_heading, comments_heading);
    // The description container normally precedes the tail. A hand-written
    // file may place it after (the tail is not last); the render always emits
    // the description first, so the container is read wherever it sits and
    // repositioned — the same "write canonical, read both" contract the
    // preamble follows.
    let desc_after_tail = desc_heading.filter(|heading| heading.start >= body_end);
    // The preamble — content between the frontmatter and the `## Description`
    // heading — is body content. The model has one slot for the description,
    // so the preamble folds in ahead of it and renders under the heading
    // (write canonical, read both): a deliberate reposition, not a loss.
    let (preamble, description) = match desc_after_tail {
        Some(_) => (rest[..body_end].trim(), rest[desc_start..].trim()),
        None => (
            desc_heading
                .filter(|heading| heading.start < body_end)
                .map_or("", |heading| rest[..heading.start].trim()),
            rest[desc_start.min(body_end)..body_end].trim(),
        ),
    };
    let body = match (preamble.is_empty(), description.is_empty()) {
        (true, _) => description.to_string(),
        (false, true) => preamble.to_string(),
        (false, false) => format!("{preamble}\n\n{description}"),
    };

    // `## Comments` is reserved for the threaded section after
    // `## History`. A level-2+ `Comments` heading inside the description
    // would be read as the comments section (and the next render would
    // emit a duplicate section) — a loud parse error instead, matching
    // the malformed-section contract. The check reuses the heading
    // parser so fenced code blocks and inline-markup titles behave
    // exactly like the section matcher.
    if crate::parse::flat_headings(&body)
        .iter()
        .any(|heading| heading.level >= 2 && heading.title == "Comments")
    {
        return Err(IssueError::Parse(format!(
            "{path}: '## Comments' must follow '## History' (found inside '## Description')"
        )));
    }

    // Locate the template section: the bare `## History` heading, or the
    // `## History` heading inside a folded block (both are the
    // `history_heading` above). The folded block's inner heading range
    // runs through the `## Comments` heading, so the history bullets are
    // its `- ` lines.
    //
    // The section is bullet-only. The folded shape marks itself with a
    // do-not-edit summary, so its own wrapper lines are allowed; a bare
    // `## History` carries no such mark, and prose written under it would
    // vanish on the next render — a loud parse error instead (the
    // malformed-section contract). Only the managed folds' structural
    // wrapper lines are allowed: a wrapper-shaped line the
    // folds do not own is a stray the render would drop, refused the same
    // way.
    let mut history = Vec::new();
    let comments_rest = match history_heading {
        Some(heading) => {
            let history_section = &rest[heading.start..heading.end];
            let allowed = crate::fold::managed_wrapper_ranges(
                rest,
                (heading.start, heading.end),
                comments_heading.map(|candidate| (candidate.start, candidate.end)),
            );
            let mut offset = 0usize;
            for (index, raw) in history_section.split('\n').enumerate() {
                let line_start = heading.start + offset;
                offset += raw.len() + 1;
                if index == 0 {
                    continue; // the heading line itself
                }
                let entry = raw.trim_end();
                if let Some(entry) = entry.strip_prefix("- ") {
                    if !entry.is_empty()
                        // Identical consecutive entries (the
                        // same-second duplicate-write signature) normalize
                        // away on read — write canonical, read both.
                        && history.last().is_none_or(|last| last != entry)
                    {
                        history.push(entry.to_string());
                    }
                } else if !entry.trim().is_empty() {
                    if crate::fold::is_folded_wrapper(entry) {
                        if crate::fold::wrapper_allowed(&allowed, line_start, raw.len()) {
                            continue;
                        }
                        return Err(stray_wrapper(path, "History"));
                    }
                    return Err(IssueError::Parse(format!(
                        "{path}: '## History' accepts only '- ' list entries; move other content into '## Description'"
                    )));
                }
            }
            // The threaded `## Comments` section canonically follows the
            // History heading; `comments` finds its fence anywhere after.
            &rest[heading.start..]
        }
        None => "",
    };
    // A managed tail is the render's last region — the description is emitted
    // first, the tail last — so content beyond the tail has no slot to be
    // re-emitted from. The `## Description` container is the exception: the
    // render carries it, so a container placed below the tail is read and
    // repositioned above. Everything else there is refused loudly rather than
    // dropped in silence.
    check_tail_placement(path, rest, &body, desc_after_tail, tail_end)?;
    // The Comments section's own content check runs after the tail check, so
    // every refused shape keeps its existing message — and a block the
    // reader cannot parse stays the reader's diagnostic (`Malformed`); this
    // check only adds refusals the suffix region cannot see.
    if let Some(heading) = comments_heading {
        check_comments_section(path, rest, heading)?;
    }
    // Tail completeness last: every line of the tail must be consumed by
    // the History slice, the comments span, or a managed fold's own
    // wrapper — anything else has no render slot and would be dropped.
    check_tail_consumed(
        path,
        rest,
        history_heading,
        comments_heading,
        (body_end, tail_end),
    )?;
    Ok((body, history, comments_rest))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]
    use super::*;

    /// The canonical fixture shape, shared with the integration suite:
    /// one history entry, `2026-08-01T11:00:00Z status: open ->
    /// in_progress`.
    const FIXTURE: &str = "---\nid: NASK-zz99\ntitle: 'A: colon title'\ntype: task\nstatus: in_progress\npriority: Medium\nlabels:\n  - bug\n  - ui\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\n## Description\n\nBody **here**.\n\n## History\n\n- 2026-08-01T11:00:00Z status: open -> in_progress\n";

    #[test]
    fn record_change_skips_reappending_an_identical_last_entry() {
        // The same-second duplicate-write
        // signature — an identical `<ts> <action>` last entry — is
        // skipped at the write boundary too ("write canonical, read
        // both"): the reader normalizes identical-consecutive entries,
        // so re-appending one would persist a transient duplicate line
        // until the next write re-canonicalizes.
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        issue.record_change("2026-08-01T11:00:00Z", "status: open -> in_progress");
        assert_eq!(
            issue.history.len(),
            1,
            "an identical last entry is not re-appended: {:?}",
            issue.history
        );
        // A distinct action sharing the second stays distinct.
        issue.record_change("2026-08-01T11:00:00Z", "priority: Medium -> High");
        assert_eq!(issue.history.len(), 2, "distinct events stay: {issue:?}");
        // The rendered document is canonical at the write boundary: the
        // identical line appears exactly once.
        let rendered = render_issue(&issue);
        assert_eq!(
            rendered
                .lines()
                .filter(|line| { *line == "- 2026-08-01T11:00:00Z status: open -> in_progress" })
                .count(),
            1,
            "write canonical: one identical entry in the rendered history: {rendered}"
        );
    }

    // --- Full-body set on an issue ---

    #[test]
    fn set_body_replaces_the_description_and_records_history() {
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        let body_before = issue.body.clone();
        assert_eq!(body_before, "Body **here**.");
        issue
            .set_body(
                "Full replacement body.\n\nWith a second paragraph.",
                "2026-08-01T12:00:00Z",
                true,
            )
            .unwrap();
        assert_eq!(
            issue.body,
            "Full replacement body.\n\nWith a second paragraph."
        );
        assert_eq!(issue.updated_at, "2026-08-01T12:00:00Z");
        assert_eq!(
            issue.history.last().map(String::as_str),
            Some("2026-08-01T12:00:00Z body: updated")
        );
        let rendered = render_issue(&issue);
        assert!(
            rendered
                .contains("## Description\n\nFull replacement body.\n\nWith a second paragraph."),
            "the new body sits inside the canonical Description container: {rendered}"
        );
    }

    #[test]
    fn set_body_strips_a_leading_description_heading() {
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        issue
            .set_body(
                "## Description\n\nHeading-carrying body.",
                "2026-08-01T12:00:00Z",
                true,
            )
            .unwrap();
        assert_eq!(issue.body, "Heading-carrying body.");
        let rendered = render_issue(&issue);
        assert_eq!(
            rendered.matches("## Description").count(),
            1,
            "no duplicate Description heading after a body carrying one: {rendered}"
        );
    }

    #[test]
    fn set_body_empty_clears_the_description_container() {
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        issue.set_body("", "2026-08-01T12:00:00Z", true).unwrap();
        assert_eq!(issue.body, "");
        let rendered = render_issue(&issue);
        assert!(
            !rendered.contains("## Description"),
            "an empty body renders no Description container artifact: {rendered}"
        );
        assert!(rendered.contains("## History"), "{rendered}");
    }

    #[test]
    fn set_body_identical_is_a_noop() {
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        let updated_before = issue.updated_at.clone();
        issue
            .set_body("Body **here**.", "2026-08-01T12:00:00Z", true)
            .unwrap();
        assert_eq!(issue.updated_at, updated_before, "no-op set bumps nothing");
        assert_eq!(issue.history.len(), 1, "no history entry on a no-op set");
    }

    #[test]
    fn set_body_refuses_without_the_allow_replace_opt_in() {
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        let body_before = issue.body.clone();
        let updated_before = issue.updated_at.clone();
        let error = issue
            .set_body("Unguarded replacement.", "2026-08-01T12:00:00Z", false)
            .expect_err("the whole-container write must be refused");
        assert!(
            matches!(error, IssueError::BodyReplaceNotAllowed),
            "the typed refusal class: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("allow_replace"),
            "the refusal names the opt-in: {message}"
        );
        assert!(
            message.contains("edit"),
            "the refusal names the section-scoped alternative: {message}"
        );
        assert_eq!(issue.body, body_before, "nothing replaced");
        assert_eq!(issue.updated_at, updated_before, "no update recorded");
        assert_eq!(issue.history.len(), 1, "no history entry on the refusal");
    }

    #[test]
    fn set_body_preserves_frontmatter_fields() {
        let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
        let id = issue.id.clone();
        let r#type = issue.r#type.clone();
        let status = issue.status;
        let priority = issue.priority;
        let labels = issue.labels.clone();
        issue
            .set_body("New body.", "2026-08-01T12:00:00Z", true)
            .unwrap();
        assert_eq!(issue.id, id);
        assert_eq!(issue.r#type, r#type);
        assert_eq!(issue.status, status);
        assert_eq!(issue.priority, priority);
        assert_eq!(issue.labels, labels);
    }

    // --- retitle with slug regeneration ---

    #[test]
    fn set_title_regenerates_the_slug_and_records_history() {
        let dir =
            crate::test_support::scratch_path(format!("nask-title-slug-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let mut issue = create_issue(&vault, "Original Title", Some("Body.")).unwrap();
        let id = issue.id.clone();
        assert_eq!(issue.slug, "original-title");

        set_title_checked(
            &vault,
            &mut issue,
            "  Retitled By Tool  ",
            "2026-08-01T12:00:00Z",
        )
        .unwrap();
        assert_eq!(issue.title, "Retitled By Tool", "the title is trimmed");
        assert_eq!(issue.slug, "retitled-by-tool");
        assert_eq!(issue.id, id, "the id is the identity — untouched");
        assert_eq!(
            issue.history.last().map(String::as_str),
            Some("2026-08-01T12:00:00Z title: Original Title -> Retitled By Tool")
        );

        // An unchanged title (after trimming) is a no-op.
        let updated_before = issue.updated_at.clone();
        let history_before = issue.history.len();
        set_title_checked(
            &vault,
            &mut issue,
            "Retitled By Tool",
            "2026-08-01T13:00:00Z",
        )
        .unwrap();
        assert_eq!(
            issue.updated_at, updated_before,
            "no-op retitle bumps nothing"
        );
        assert_eq!(issue.history.len(), history_before);

        // An empty title is refused loudly; nothing changes.
        let error = set_title_checked(&vault, &mut issue, "   ", "2026-08-01T13:00:00Z")
            .expect_err("an empty title must be refused");
        assert!(error.to_string().contains("must not be empty"), "{error}");
        assert_eq!(issue.title, "Retitled By Tool");

        // A non-ASCII title derives an empty slug and falls back to the
        // `<id>.md` filename, mirroring the create path.
        set_title_checked(&vault, &mut issue, "نسک", "2026-08-01T14:00:00Z").unwrap();
        assert_eq!(issue.slug, "");

        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn set_title_rejects_line_break_titles_without_mutation() {
        // The History renderer emits one `- ` list item per action and
        // the parser accepts only `- ` items, so a raw break in the
        // `title: A -> B` entry leaves the materialized issue
        // unparseable — after the write has already landed.
        let dir =
            crate::test_support::scratch_path(format!("nask-title-break-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let mut issue = create_issue(&vault, "Original Title", Some("Body.")).unwrap();
        let title_before = issue.title.clone();
        let slug_before = issue.slug.clone();
        let history_before = issue.history.clone();
        let updated_before = issue.updated_at.clone();
        for (kind, bad) in [
            ("LF", "First line\nSecond line"),
            ("CR", "First line\rSecond line"),
            ("CRLF", "First line\r\nSecond line"),
        ] {
            let error = set_title_checked(&vault, &mut issue, bad, "2026-08-01T12:00:00Z")
                .expect_err("a line-break title must be refused");
            assert!(
                matches!(error, IssueError::LineBreak(_)),
                "{kind}: the shared line-safety guard reports a line break: {error:?}"
            );
            assert!(
                error.to_string().contains("single line"),
                "{kind}: the refusal names the single-line contract: {error}"
            );
        }
        assert_eq!(issue.title, title_before, "no title mutation on refusal");
        assert_eq!(issue.slug, slug_before, "no slug mutation on refusal");
        assert_eq!(issue.history, history_before, "no history entry on refusal");
        assert_eq!(issue.updated_at, updated_before, "no timestamp bump");

        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn set_title_escapes_a_multiline_old_title_in_the_history_entry() {
        // A hand-written double-quoted scalar carries `\n` escapes, so the
        // parsed old title holds real breaks; the `title: A -> B` entry
        // must stay one physical line — the shape that broke the corpus.
        let text = "---\nid: NASK-ml02\ntitle: \"[A]\\n[B]\"\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n";
        let dir = crate::test_support::scratch_path(format!(
            "nask-title-multiline-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let mut issue = parse_issue("issues/NASK-ml02.md", text).expect("the fixture parses");
        assert_eq!(
            issue.title, "[A]\n[B]",
            "the parsed title carries the breaks"
        );

        set_title_checked(&vault, &mut issue, "Single Line", "2026-08-01T12:00:00Z").unwrap();
        assert_eq!(
            issue.history.last().map(String::as_str),
            Some("2026-08-01T12:00:00Z title: [A]\\n[B] -> Single Line"),
            "the old title's breaks render as one physical line"
        );
        let rendered = render_issue(&issue);
        parse_issue("issues/NASK-ml02.md", &rendered)
            .expect("the render with the escaped entry must parse");

        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn set_title_slug_collision_reuses_the_create_disambiguation() {
        let dir =
            crate::test_support::scratch_path(format!("nask-title-collide-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let mut issue = create_issue(&vault, "First Title", Some("a")).unwrap();
        let other = create_issue(&vault, "Target Slug", Some("b")).unwrap();
        assert_eq!(other.slug, "target-slug");

        set_title_checked(&vault, &mut issue, "Target Slug", "2026-08-01T12:00:00Z").unwrap();
        assert_eq!(
            issue.slug, "target-slug-2",
            "the create-path suffix applies"
        );
        assert_eq!(other.slug, "target-slug", "the existing slug is untouched");

        fs::remove_dir_all(&vault.root).ok();
    }
}

#[cfg(test)]
mod write_seam_tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]
    use super::*;

    fn temp_vault(name: &str) -> crate::vault::Vault {
        let dir =
            crate::test_support::scratch_path(format!("nask-seam-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crate::vault::Vault::init(&dir, "NASK").unwrap()
    }

    #[test]
    fn status_move_binds_the_cas_to_the_current_path() {
        // The lock-held inner CAS must bind to the CURRENT
        // on-disk path, not the NEW status path. A same-path write that
        // lands between the unlocked outer preflight and the inner lock
        // (writer B) would otherwise be silently lost by the status move
        // (writer A): the new-status target does not exist yet, the old
        // `md_missing` arm skipped the re-check, and the stale-copy
        // sweep removed B's file. Two logical writers, interleaved
        // through the public write seam, deterministically.
        let vault = temp_vault("write-move");
        let issue = create_issue(&vault, "Move race", Some("original body")).unwrap();
        let stale = issue.version();

        // Writer B: a same-path body write lands after A's outer
        // preflight (v2 on disk, still `open`).
        let mut writer_b = issue.clone();
        writer_b
            .set_body("B body.", "2026-09-12T00:00:00Z", true)
            .unwrap();
        write_issue(&vault, &writer_b).unwrap();

        // Writer A: a status move carrying the PRE-B token. It must fail
        // loudly (stale), not silently overwrite B's lineage.
        let mut writer_a = issue.clone();
        writer_a.status = IssueStatus::InProgress;
        let error = write_issue_inner(&vault, &writer_a, true, true, Some(&stale))
            .expect_err("the stale status move must fail loudly");
        assert!(
            matches!(
                error,
                IssueError::Precondition(crate::mutation::PreconditionError::Failed { .. })
            ),
            "expected the failed precondition class, got {error:?}"
        );

        // B's write survives byte-for-byte: no silent lost update, no
        // sweep of the opposite-status file.
        let after = read_issue(&vault, &issue.id).unwrap();
        assert_eq!(after.body, "B body.");
        assert_eq!(after.status, IssueStatus::Open);
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn same_status_stale_write_still_fails() {
        // Companion case: the same-status path (target == current
        // path) keeps its CAS — a stale same-status write fails loudly.
        let vault = temp_vault("write-same-status");
        let issue = create_issue(&vault, "Same status", Some("original")).unwrap();
        let stale = issue.version();
        let mut writer_b = issue.clone();
        writer_b
            .set_body("B body.", "2026-09-12T00:00:00Z", true)
            .unwrap();
        write_issue(&vault, &writer_b).unwrap();
        let mut writer_a = issue.clone();
        writer_a
            .set_body("A body.", "2026-09-12T00:00:01Z", true)
            .unwrap();
        let error = write_issue_inner(&vault, &writer_a, true, true, Some(&stale))
            .expect_err("the stale same-status write must fail");
        assert!(
            matches!(
                error,
                IssueError::Precondition(crate::mutation::PreconditionError::Failed { .. })
            ),
            "expected the failed precondition class, got {error:?}"
        );
        assert_eq!(read_issue(&vault, &issue.id).unwrap().body, "B body.");
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn cross_status_stale_move_binds_to_the_moved_file() {
        // Companion case: B moves the issue (open -> in_progress);
        // A's stale move (open -> deferred) must fail against the moved
        // file, never the phantom new-status target.
        let vault = temp_vault("write-cross-move");
        let issue = create_issue(&vault, "Cross move", Some("original")).unwrap();
        let stale = issue.version();
        let mut writer_b = issue.clone();
        writer_b.status = IssueStatus::InProgress;
        write_issue_checked(&vault, &writer_b, &stale).unwrap();
        let mut writer_a = issue.clone();
        writer_a.status = IssueStatus::Deferred;
        let error = write_issue_inner(&vault, &writer_a, true, true, Some(&stale))
            .expect_err("the stale cross-status move must fail");
        assert!(
            matches!(
                error,
                IssueError::Precondition(crate::mutation::PreconditionError::Failed { .. })
            ),
            "expected the failed precondition class, got {error:?}"
        );
        assert_eq!(
            read_issue(&vault, &issue.id).unwrap().status,
            IssueStatus::InProgress
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn archive_close_between_preflight_and_lock_is_not_shadowed() {
        // B closes the issue (compaction removes the markdown)
        // between A's unlocked outer preflight and A's lock-held write.
        // A's stale MARKDOWN token must fail the precondition against the
        // archive fold — never resurrect a live file that shadows the
        // archived close.
        let vault = temp_vault("write-archive-race");
        let issue = create_issue(&vault, "Archive race", Some("original body")).unwrap();
        let stale = issue.version();
        let mut closer = issue.clone();
        closer.status = IssueStatus::Closed;
        write_issue_checked(&vault, &closer, &stale).unwrap();
        assert!(
            find_issue_path(&vault, &issue.id).is_err(),
            "the close compacted the markdown away"
        );
        assert_eq!(
            crate::archive::read_archived(&vault, &issue.id)
                .unwrap()
                .expect("the close left an archive record")
                .status,
            IssueStatus::Closed
        );

        let mut writer_a = issue.clone();
        writer_a.status = IssueStatus::InProgress;
        let error = write_issue_inner(&vault, &writer_a, true, true, Some(&stale))
            .expect_err("the stale move must not shadow the archived close");
        assert!(
            matches!(
                error,
                IssueError::Precondition(crate::mutation::PreconditionError::Failed { .. })
            ),
            "expected the failed precondition class, got {error:?}"
        );
        assert!(
            find_issue_path(&vault, &issue.id).is_err(),
            "no live shadow file was resurrected"
        );
        assert_eq!(
            crate::archive::read_archived(&vault, &issue.id)
                .unwrap()
                .expect("the archived close survives")
                .status,
            IssueStatus::Closed
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn genuinely_archived_materialization_accepts_the_fold_token() {
        // Companion case: the intended arm stays open — a genuinely
        // archived issue materializes when the token IS the fold token.
        let vault = temp_vault("write-archive-materialize");
        let issue = create_issue(&vault, "Archive reopen", Some("body")).unwrap();
        let mut closer = issue.clone();
        closer.status = IssueStatus::Closed;
        write_issue_checked(&vault, &closer, &issue.version()).unwrap();
        let archived = crate::archive::read_archived(&vault, &issue.id)
            .unwrap()
            .expect("archived record");
        let fold_token = archived.version();
        let mut reopener = archived;
        reopener.status = IssueStatus::InProgress;
        write_issue_inner(&vault, &reopener, true, true, Some(&fold_token))
            .expect("the fold token must materialize the archived issue");
        assert_eq!(
            read_issue(&vault, &issue.id).unwrap().status,
            IssueStatus::InProgress
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn versioned_write_refuses_a_trashed_issue() {
        // Sequential repro: delete preserves
        // the fold, so the pre-delete token EQUALS the trash record's
        // version — token equality alone cannot discriminate a write
        // intent from a delete. The versioned write must refuse outright,
        // never resurrect the deleted issue.
        let vault = temp_vault("write-trash-refusal");
        let issue = create_issue(&vault, "Trash refusal", Some("body")).unwrap();
        let token = issue.version();
        delete_issue_checked(&vault, &issue.id, &token).unwrap();
        let trashed = crate::archive::read_trashed(&vault, &issue.id)
            .unwrap()
            .expect("trash record");
        assert_eq!(
            trashed.version(),
            token,
            "the delete preserves the fold: token equality cannot discriminate"
        );

        let mut writer = issue.clone();
        writer.status = IssueStatus::InProgress;
        let error = write_issue_inner(&vault, &writer, true, true, Some(&token))
            .expect_err("a versioned write must refuse a trashed issue");
        assert!(
            matches!(error, IssueError::Trashed { .. }),
            "expected Trashed, got {error:?}"
        );
        assert!(
            find_issue_path(&vault, &issue.id).is_err(),
            "no live file may be resurrected"
        );
        assert!(
            crate::archive::read_trashed(&vault, &issue.id)
                .unwrap()
                .is_some(),
            "the trash record is intact"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn materialization_refuses_a_trashed_issue() {
        // The hybrid-hydration arms (CLI `issue edit`, the
        // archived body-edit path) must not resurrect a deleted issue.
        let vault = temp_vault("write-trash-materialize");
        let issue = create_issue(&vault, "Trash materialize", Some("body")).unwrap();
        let token = issue.version();
        delete_issue_checked(&vault, &issue.id, &token).unwrap();
        let trashed = crate::archive::read_trashed(&vault, &issue.id)
            .unwrap()
            .expect("trash record");
        let error = materialize_issue(&vault, &trashed)
            .expect_err("materialize_issue must refuse a trashed issue");
        assert!(
            matches!(error, IssueError::Trashed { .. }),
            "materialize_issue: {error:?}"
        );
        let error = materialize_issue_locked(&vault, &trashed)
            .expect_err("materialize_issue_locked must refuse a trashed issue");
        assert!(
            matches!(error, IssueError::Trashed { .. }),
            "materialize_issue_locked: {error:?}"
        );
        assert!(
            find_issue_path(&vault, &issue.id).is_err(),
            "no live file may be resurrected"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn restore_revives_and_writes_bind_the_live_file() {
        // The sanctioned reversal stays fully functional —
        // restore rehydrates the record and prunes it; versioned writes
        // then bind the live file normally.
        let vault = temp_vault("write-trash-restore");
        let issue = create_issue(&vault, "Trash restore", Some("body")).unwrap();
        let token = issue.version();
        delete_issue_checked(&vault, &issue.id, &token).unwrap();
        let path = restore_issue(&vault, &issue.id).expect("restore revives the issue");
        assert!(path.exists(), "the restored file exists");
        assert!(
            crate::archive::read_trashed(&vault, &issue.id)
                .unwrap()
                .is_none(),
            "the trash record was pruned"
        );
        let live = read_issue(&vault, &issue.id).unwrap();
        let mut writer = live.clone();
        writer.status = IssueStatus::InProgress;
        write_issue_inner(&vault, &writer, true, true, Some(&live.version()))
            .expect("a write after restore binds the live file");
        assert_eq!(
            read_issue(&vault, &issue.id).unwrap().status,
            IssueStatus::InProgress
        );
        // A second delete/restore cycle behaves identically: the refusal
        // is not a one-shot state.
        let live = read_issue(&vault, &issue.id).unwrap();
        delete_issue_checked(&vault, &issue.id, &live.version()).unwrap();
        let mut stale = live.clone();
        stale.status = IssueStatus::Deferred;
        let error = write_issue_inner(&vault, &stale, true, true, Some(&live.version()))
            .expect_err("the second cycle refuses too");
        assert!(matches!(error, IssueError::Trashed { .. }), "{error:?}");
        restore_issue(&vault, &issue.id).expect("the second restore revives");
        assert_eq!(
            read_issue(&vault, &issue.id).unwrap().status,
            IssueStatus::InProgress,
            "restore preserves the deleted state"
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[cfg(test)]
mod repair_lock_tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]
    use super::*;

    #[test]
    fn repair_after_editor_edit_holds_the_per_issue_lock() {
        // The post-editor repair must serialize against
        // concurrent writers. With the per-issue lock held, the repair
        // blocks (it cannot proceed to its read-modify-write); releasing
        // the lock lets it complete.
        use std::time::Duration;
        let dir =
            crate::test_support::scratch_path(format!("nask-repair-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let issue = create_issue(&vault, "Lock probe", Some("body")).unwrap();
        let path = find_issue_path(&vault, &issue.id).unwrap();

        let lock = crate::edit_batch::lock_issue(&vault, &issue.id).unwrap();
        let handle = std::thread::spawn(move || repair_after_editor_edit(&vault, &issue.id, &path));
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            !handle.is_finished(),
            "the repair must block while the per-issue lock is held"
        );
        drop(lock);
        handle
            .join()
            .unwrap()
            .expect("repair succeeds after release");
        fs::remove_dir_all(&dir).ok();
    }

    /// Run `repair` on another thread and prove it cannot complete while
    /// `hold` is live, then that it lands once the hold is released.
    /// `while_held` runs between the negative assertion and the release, so
    /// a row can land the concurrent write the key is meant to exclude
    /// inside the window the key closes.
    ///
    /// This is also the lock-removal control: strip the matching acquisition
    /// from [`guarded_move`] and the first leg reports a completed repair
    /// instead of timing out.
    fn assert_repair_waits_for(
        vault: &crate::vault::Vault,
        hold: std::fs::File,
        repair: fn(&crate::vault::Vault) -> Result<RepairOutcome, IssueError>,
        while_held: impl FnOnce(),
    ) {
        use std::sync::mpsc;
        use std::time::Duration;
        let root = vault.root.clone();
        let (sender, receiver) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = crate::vault::Vault::discover(&root)
                .map_err(|error| error.to_string())
                .and_then(|vault| repair(&vault).map_err(|error| error.to_string()));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(result) => panic!("the repair completed while the key was held: {result:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the repair panicked before reporting")
            }
        }
        while_held();
        drop(hold);
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(_)) => {}
            Ok(Err(message)) => panic!("the repair failed after release: {message}"),
            Err(error) => panic!("the repair did not report: {error}"),
        }
        handle.join().expect("the repair thread joins");
    }

    /// The canonical issue fixture (the integration suite's shape).
    const FIXTURE: &str = "---\nid: NASK-zz99\ntitle: 'A: colon title'\ntype: task\nstatus: in_progress\npriority: Medium\nlabels:\n  - bug\n  - ui\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\n## Description\n\nBody **here**.\n";

    /// One misplaced issue file in `closed/` whose frontmatter says `open`.
    fn misplaced_issue_vault(name: &str) -> (crate::vault::Vault, PathBuf) {
        let dir =
            crate::test_support::scratch_path(format!("nask-g2b-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let closed = vault.issues_dir().join("closed");
        fs::create_dir_all(&closed).unwrap();
        let mut issue = parse_issue("NASK-1ay0u7", FIXTURE).unwrap();
        issue.id = "NASK-1ay0u7".to_string();
        issue.status = IssueStatus::Open;
        let source = closed.join("NASK-1ay0u7.md");
        fs::write(&source, render_issue(&issue)).unwrap();
        (vault, source)
    }

    /// D4 — the layout repair's critical section takes the destination
    /// directory key (`path:<issues>/<status>`), so a cooperating writer
    /// holding it blocks the move.
    #[test]
    fn fix_layout_waits_for_the_destination_directory_key() {
        let (vault, _source) = misplaced_issue_vault("layout-dir-key");
        let hold =
            crate::edit_batch::lock_target_path(&vault, &vault.issues_dir().join("open")).unwrap();
        assert_repair_waits_for(&vault, hold, fix_layout, || {});
        assert!(
            vault
                .issues_dir()
                .join("open")
                .join("NASK-1ay0u7.md")
                .is_file(),
            "the move lands once the directory key is released"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// D4 — the same critical section takes the SOURCE file key: the
    /// destination is derived from the source's bytes, so a writer holding
    /// the source serialises against the repair.
    #[test]
    fn fix_layout_waits_for_the_source_file_key() {
        let (vault, source) = misplaced_issue_vault("layout-file-key");
        let hold = crate::edit_batch::lock_target_path(&vault, &source).unwrap();
        assert_repair_waits_for(&vault, hold, fix_layout, || {});
        assert!(
            !source.exists(),
            "the source left once the key was released"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// D4 — the slug migration takes its destination directory (the
    /// source's own parent) under the same key class.
    #[test]
    fn fix_slug_migration_waits_for_the_destination_directory_key() {
        let dir = crate::test_support::scratch_path(format!(
            "nask-g2b-slugs-dir-key-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let open = vault.issues_dir().join("open");
        fs::create_dir_all(&open).unwrap();
        fs::write(
            open.join("NASK-a1b2c3.md"),
            "---\nid: \"NASK-a1b2c3\"\ntitle: \"First probe\"\ntype: \"task\"\nstatus: \"open\"\npriority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n",
        )
        .unwrap();
        let hold = crate::edit_batch::lock_target_path(&vault, &open).unwrap();
        assert_repair_waits_for(&vault, hold, fix_slug_migration, || {});
        assert!(
            open.join("NASK-a1b2c3-first-probe.md").is_file(),
            "the rename lands once the directory key is released"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// Every file under `issues/` that addresses `id`: the stem names the
    /// id (`stem_addresses_id`) or the parsed frontmatter id is `id`. This is
    /// the mover's whole address surface, so a row asserting "exactly one
    /// copy addresses the id" cannot miss a duplicate under the other form.
    fn files_addressing(vault: &crate::vault::Vault, id: &str) -> Vec<PathBuf> {
        crate::index::markdown_files(vault, &vault.issues_dir())
            .expect("the issue tree walks")
            .into_iter()
            .filter(|path| {
                let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
                stem_addresses_id(stem, id)
                    || fs::read_to_string(path)
                        .ok()
                        .and_then(|text| parse_issue(&path.display().to_string(), &text).ok())
                        .is_some_and(|issue| issue.id == id)
            })
            .collect()
    }

    /// The layout move holds `issue:<frontmatter id>`, so a writer keyed by
    /// the issue cannot land between the mover's read and its rename. Two
    /// legs, because a hook-only row passes under either implementation:
    ///
    /// - leg 1 (state): the edit lands through the `after_plan` hook, before
    ///   the pass's first key, and the move carries the repaired bytes;
    /// - leg 2 (exclusion, the strip target): the edit lands while the issue
    ///   key is held, and only the mover's own hold serialises it.
    ///
    /// The exclusion half is the same assertion the rename-versus-layout
    /// exclusion row makes; that row should consume this one rather than
    /// re-derive it, so the two cannot drift. The state halves differ (this
    /// one asserts the edit survives the move), so neither row is redundant.
    #[test]
    fn fix_layout_waits_for_the_issue_key_and_the_edit_survives_the_move() {
        // Leg 1 — state. The hook fires after the plan and before the first
        // key, so the edit completes whatever `guarded_move` takes.
        let (vault, source) = misplaced_issue_vault("layout-issue-key-state");
        let hook_vault = &vault;
        let hook_source = source;
        let after_plan = move |_pass: usize| {
            repair_after_editor_edit(hook_vault, "NASK-1ay0u7", &hook_source)
                .expect("the edit lands before the plan's first key");
        };
        let after_pass = |_pass: usize| {};
        let hooks = RepairHooks {
            after_plan: &after_plan,
            after_pass: &after_pass,
        };
        fix_layout_with_hooks_for_test(&vault, &hooks).expect("the layout repair completes");
        let landed = vault.issues_dir().join("open").join("NASK-1ay0u7.md");
        assert_eq!(
            files_addressing(&vault, "NASK-1ay0u7"),
            vec![landed],
            "exactly one file addresses the id, at its canonical status path"
        );
        let repaired = read_issue(&vault, "NASK-1ay0u7").expect("the moved issue reads");
        assert!(
            repaired
                .history
                .iter()
                .any(|entry| entry.ends_with(" updated")),
            "the move carries the edit that landed before it: {:?}",
            repaired.history
        );
        fs::remove_dir_all(&vault.root).ok();

        // Leg 2 — exclusion. The edit is written by hand while the issue key
        // is held: the module is in-crate, so `write_atomic` is reachable and
        // takes no key, which is what a non-cooperating writer looks like.
        let (vault, source) = misplaced_issue_vault("layout-issue-key-hold");
        let hold = crate::edit_batch::lock_issue(&vault, "NASK-1ay0u7").unwrap();
        let held_source = source;
        let while_held = move || {
            let text = fs::read_to_string(&held_source).expect("the misplaced file reads");
            let mut issue = parse_issue(&held_source.display().to_string(), &text)
                .expect("the misplaced file parses");
            issue.record_change(&now_rfc3339(), "updated");
            crate::edit_batch::write_atomic(&held_source, &render_issue(&issue))
                .expect("the unkeyed write lands");
        };
        assert_repair_waits_for(&vault, hold, fix_layout, while_held);
        let landed = vault.issues_dir().join("open").join("NASK-1ay0u7.md");
        assert_eq!(
            files_addressing(&vault, "NASK-1ay0u7"),
            vec![landed],
            "exactly one file addresses the id, at its canonical status path"
        );
        let repaired = read_issue(&vault, "NASK-1ay0u7").expect("the moved issue reads");
        assert!(
            repaired
                .history
                .iter()
                .any(|entry| entry.ends_with(" updated")),
            "the move carries the edit written under the hold: {:?}",
            repaired.history
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The slug migration holds `issue:<frontmatter id>`, so the rename's
    /// issue write — which re-reads the issue by id under its own holds —
    /// cannot land between the migration's read and its rename.
    ///
    /// Leg 1 is the strip target: hold the issue key, run the migration,
    /// assert it does not complete inside the hold, release, assert the
    /// rename landed.
    ///
    /// Leg 2 is a state control, not a strip target. With the migration
    /// landed, the rename resolves the issue by id under its holds and so
    /// reads the slugged file, whose derived slug is the migrated one; the
    /// write targets that file and the stale-copy sweep removes nothing, so
    /// leg 2 passes with and without this fix. What it proves is
    /// composition: the migration's rename survives a rename of the
    /// document the issue links. The window where the migration lands
    /// between a caller's read and its write is covered by
    /// [`a_stale_slug_write_does_not_resurrect_the_legacy_stem`], which
    /// pins the writer's under-hold stem settlement.
    ///
    /// Neither leg duplicates the rename-versus-layout exclusion row: that
    /// row holds the same key against the layout repair and asserts the
    /// rename then plans consistently; this row asserts the migration's own
    /// outcome and the body's rewritten destination.
    #[test]
    fn fix_slug_migration_waits_for_the_issue_key_and_the_migration_survives_a_rename() {
        let dir = crate::test_support::scratch_path(format!(
            "nask-g2b-slugs-issue-key-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let open = vault.issues_dir().join("open");
        fs::create_dir_all(&open).unwrap();
        let legacy = open.join("NASK-a1b2c3.md");
        fs::write(
            &legacy,
            "---\nid: \"NASK-a1b2c3\"\ntitle: \"First probe\"\ntype: \"task\"\nstatus: \"open\"\npriority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nlinks to [t](../../docs/t.md)\n",
        )
        .unwrap();
        let docs = vault.docs_dir();
        fs::create_dir_all(&docs).unwrap();
        let linked_doc = docs.join("t.md");
        fs::write(
            &linked_doc,
            "---\nid: NASK-doc001\ntype: doc\ntitle: Target\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Target\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\n",
        )
        .unwrap();

        // Leg 1 — exclusion.
        let hold = crate::edit_batch::lock_issue(&vault, "NASK-a1b2c3").unwrap();
        assert_repair_waits_for(&vault, hold, fix_slug_migration, || {});
        let migrated = open.join("NASK-a1b2c3-first-probe.md");
        assert!(
            migrated.is_file(),
            "the migration lands once the issue key is released"
        );

        // Leg 2 — state control: the migration's rename survives a rename of
        // the linked document.
        let version = crate::doc::read_doc(&vault, &linked_doc.display().to_string())
            .expect("the linked document reads")
            .version();
        crate::doc::doc_rename_checked(&vault, "t", "t2", &version).expect("the rename lands");
        assert_eq!(
            files_addressing(&vault, "NASK-a1b2c3"),
            vec![migrated],
            "exactly one file addresses the id, at the migrated stem"
        );
        assert!(
            !legacy.exists(),
            "the legacy stem is not resurrected by the rename"
        );
        let body = read_issue(&vault, "NASK-a1b2c3")
            .expect("the migrated issue reads")
            .body;
        let emitted = crate::link_form::emit(
            "issues/open/NASK-a1b2c3-first-probe.md",
            "docs/knowledge/t2.md",
        );
        assert!(
            body.contains(&emitted),
            "the body carries the rewritten destination {emitted:?}: {body}"
        );
        assert!(docs.join("knowledge/t2.md").is_file(), "the document moved");
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The stale legacy-stem fixture: `issues/open/<id>.md` with a title
    /// that derives `first-probe`, parsed before `fix_slug_migration`
    /// renames the file. Returns the vault, the pre-migration `Issue`
    /// (slug `""`) with its captured version token, and both stems.
    fn stale_legacy_issue(name: &str) -> (crate::vault::Vault, Issue, String, PathBuf, PathBuf) {
        let dir =
            crate::test_support::scratch_path(format!("nask-g2b-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let open = vault.issues_dir().join("open");
        fs::create_dir_all(&open).unwrap();
        let legacy = open.join("NASK-a1b2c3.md");
        let text = "---\nid: \"NASK-a1b2c3\"\ntitle: \"First probe\"\ntype: \"task\"\nstatus: \"open\"\npriority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n";
        fs::write(&legacy, text).unwrap();
        let stale = parse_issue(&legacy.display().to_string(), text).unwrap();
        assert_eq!(stale.slug, "", "the legacy stem derives no slug");
        let token = stale.version();
        let migrated = open.join("NASK-a1b2c3-first-probe.md");
        let outcome = fix_slug_migration(&vault).expect("the migration runs");
        assert_eq!(outcome.moved, vec![(legacy.clone(), migrated.clone())]);
        (vault, stale, token, legacy, migrated)
    }

    /// A caller that parsed an issue at the legacy `<ID>.md` stem carries
    /// `slug == ""`; the slug migration then renames the file, which leaves
    /// the bytes — and therefore the caller's version token — unchanged.
    /// The writer must settle the target's stem against the live file under
    /// the per-issue hold: deriving it from the carried slug would write
    /// `issues/open/<id>.md` back and sweep the migrated file, silently
    /// undoing the migration.
    ///
    /// The strip target is the under-hold settlement (the slug resolution
    /// in `write_issue_inner`): drop it and the stale write lands at
    /// `issues/open/<id>.md` with the migrated file swept.
    #[test]
    fn a_stale_slug_write_does_not_resurrect_the_legacy_stem() {
        let (vault, stale, token, legacy, migrated) = stale_legacy_issue("stale-slug");

        // The stale write passes the token check (a rename changes no
        // bytes) and must land at the migrated stem.
        let written = write_issue_checked(&vault, &stale, &token);
        assert!(
            !legacy.exists() && migrated.is_file(),
            "the stale write must not resurrect the legacy stem: \
             outcome={written:?} legacy={} slugged={}",
            legacy.exists(),
            migrated.is_file()
        );
        assert_eq!(
            written.expect("the stale write lands"),
            migrated,
            "the stale write lands at the migrated stem"
        );
        assert_eq!(
            files_addressing(&vault, "NASK-a1b2c3"),
            vec![migrated],
            "exactly one file claims the id, at the migrated stem"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// A close whose write settles the stem must compact the file it
    /// actually wrote. The compaction removes the written target; deriving
    /// the removal path from the carried slug would remove the
    /// non-existent legacy path, take the `NotFound` arm, and leave the
    /// freshly written closed markdown live beside the appended record.
    ///
    /// The strip target is the compaction's removal path: pass the
    /// carried-slug path (`issue_path_for(..., &issue.slug)`) instead of
    /// the written target and this row reds with the surviving file.
    #[test]
    fn a_stale_slug_close_leaves_no_markdown() {
        let (vault, mut stale, token, _legacy, migrated) = stale_legacy_issue("stale-slug-close");
        stale.status = IssueStatus::Closed;
        let written = write_issue_checked(&vault, &stale, &token).expect("the close lands");
        let landed = vault
            .issues_dir()
            .join("closed")
            .join("NASK-a1b2c3-first-probe.md");
        assert_eq!(written, landed, "the close writes at the settled stem");
        assert!(
            !migrated.exists() && !landed.exists(),
            "a close must leave no live markdown: written={written:?} remaining={:?}",
            files_addressing(&vault, "NASK-a1b2c3")
        );
        let archived = crate::archive::read_archived(&vault, "NASK-a1b2c3")
            .expect("the archive reads")
            .expect("the close appended a record");
        assert_eq!(
            archived.version(),
            stale.version(),
            "the record carries the written render"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The CLI/MCP close composes through the placement seam
    /// (`write_issue_placed_checked`, `title = None`), which resolves the
    /// destination slug and then takes the same writer. The compaction tail
    /// is the same arm; this row pins the product close shape rather than
    /// only the library one.
    #[test]
    fn a_stale_slug_close_through_placement_leaves_no_markdown() {
        let (vault, mut stale, token, _legacy, migrated) =
            stale_legacy_issue("stale-slug-placed-close");
        stale.status = IssueStatus::Closed;
        let written =
            write_issue_placed_checked(&vault, &mut stale, &token).expect("the placed close lands");
        let landed = vault
            .issues_dir()
            .join("closed")
            .join("NASK-a1b2c3-first-probe.md");
        assert_eq!(
            written, landed,
            "the placed close writes at the settled stem"
        );
        assert!(
            !migrated.exists() && !landed.exists(),
            "a placed close must leave no live markdown: written={written:?} remaining={:?}",
            files_addressing(&vault, "NASK-a1b2c3")
        );
        let archived = crate::archive::read_archived(&vault, "NASK-a1b2c3")
            .expect("the archive reads")
            .expect("the placed close appended a record");
        assert_eq!(
            archived.version(),
            stale.version(),
            "the record carries the written render"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The non-archive control: a stale status move (no compaction) keeps
    /// the settled stem and leaves exactly one live file. It passes with
    /// and without the compaction fix, so it guards the settlement's other
    /// tail rather than the close arm.
    #[test]
    fn a_stale_slug_status_move_keeps_the_settled_stem() {
        let (vault, mut stale, token, legacy, migrated) = stale_legacy_issue("stale-slug-move");
        stale.status = IssueStatus::InProgress;
        let written = write_issue_checked(&vault, &stale, &token).expect("the move lands");
        let landed = vault
            .issues_dir()
            .join("in_progress")
            .join("NASK-a1b2c3-first-probe.md");
        assert_eq!(written, landed, "the move writes at the settled stem");
        assert!(
            !legacy.exists() && !migrated.exists(),
            "the old copies leave"
        );
        assert_eq!(
            files_addressing(&vault, "NASK-a1b2c3"),
            vec![landed],
            "exactly one file claims the id, at the settled stem"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The settlement never overrides a deliberate slug decision. A retitle
    /// whose new title derives no slug clears the stem on purpose
    /// (`set_title_checked` mirrors the create path's `<id>.md` fallback),
    /// so the writer keeps the caller's empty stem and the retitle renames
    /// the file to the legacy path instead of adopting the live slug.
    #[test]
    fn a_retitle_to_a_slugless_title_clears_the_stem() {
        let dir = crate::test_support::scratch_path(format!(
            "nask-g2b-slugless-retitle-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let mut issue = create_issue(&vault, "Slug probe", Some("body")).unwrap();
        let slugged = find_issue_path(&vault, &issue.id).unwrap();
        assert_eq!(
            issue.slug, "slug-probe",
            "the fixture carries a title-derived slug"
        );
        let token = issue.version();
        let legacy = vault
            .issues_dir()
            .join("open")
            .join(format!("{}.md", issue.id));
        let written = retitle_issue_checked(&vault, &mut issue, "نسک", &now_rfc3339(), &token)
            .expect("a slugless retitle lands");
        assert_eq!(
            written, legacy,
            "the cleared stem is the retitle's declared outcome"
        );
        assert!(!slugged.exists(), "the old slugged file is swept");
        assert_eq!(files_addressing(&vault, &issue.id), vec![legacy]);
        fs::remove_dir_all(&vault.root).ok();
    }
}

/// The delete and restore entry points' per-issue key. Both must lock the
/// id the bytes carry, never the caller's spelling: `find_issue_path`
/// resolves a full `<ID>-<slug>` stem, and a lock on that spelling is a key
/// no writer shares.
#[cfg(test)]
mod lifecycle_key_tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]
    use super::*;

    /// The scratch vault, its live issue, and the full `file_stem` the
    /// caller can address it by (the spelling that names no lock key).
    fn slugged_issue(name: &str) -> (crate::vault::Vault, Issue, PathBuf, String) {
        let dir = crate::test_support::scratch_path(format!(
            "nask-lifecycle-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let vault = crate::vault::Vault::init(&dir, "NASK").unwrap();
        let created = create_issue(&vault, "Slug probe", Some("body")).unwrap();
        let live = find_issue_path(&vault, &created.id).unwrap();
        let full_stem = live
            .file_stem()
            .and_then(OsStr::to_str)
            .expect("the fixture stem is UTF-8")
            .to_string();
        assert_ne!(
            full_stem, created.id,
            "the fixture must carry a slug: {full_stem}"
        );
        let issue = read_issue(&vault, &created.id).unwrap();
        (vault, issue, live, full_stem)
    }

    /// Run the checked delete on another thread and prove it cannot complete
    /// while `hold` is live, then that it lands once the hold is released.
    ///
    /// This is the key-removal control: take the lock on the caller's
    /// spelling instead of the parsed id and the delete completes inside the
    /// hold.
    fn assert_delete_waits_for(
        vault: &crate::vault::Vault,
        hold: std::fs::File,
        reference: String,
        token: String,
    ) -> PathBuf {
        use std::sync::mpsc;
        use std::time::Duration;
        let root = vault.root.clone();
        let (sender, receiver) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let vault = crate::vault::Vault::discover(&root).expect("the vault re-discovers");
            let _ = sender.send(delete_issue_checked(&vault, &reference, &token));
        });
        match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(result) => panic!("the delete completed while the key was held: {result:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the delete panicked before reporting")
            }
        }
        drop(hold);
        let path = match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(path)) => path,
            Ok(Err(error)) => panic!("the delete failed after release: {error}"),
            Err(error) => panic!("the delete did not report: {error}"),
        };
        handle.join().expect("the delete thread joins");
        path
    }

    /// The checked delete holds `issue:<frontmatter id>`, so a delete
    /// addressed by the full `<ID>-<slug>` stem — which `find_issue_path`
    /// resolves but which names no key any writer takes — serialises with
    /// every canonical writer.
    ///
    /// The strip: lock the caller's spelling instead of the parsed id and
    /// the delete completes inside the hold, failing here at the timeout.
    #[test]
    fn delete_by_the_full_slug_stem_waits_for_the_canonical_issue_key() {
        let (vault, issue, live, full_stem) = slugged_issue("delete-key");
        let token = issue.version();
        let hold = crate::edit_batch::lock_issue(&vault, &issue.id).unwrap();
        let trashed = assert_delete_waits_for(&vault, hold, full_stem, token);
        assert!(!live.exists(), "the delete removes the file");
        let record = crate::archive::read_trashed(&vault, &issue.id)
            .unwrap()
            .expect("the trash log carries the record");
        assert_eq!(record.id, issue.id, "the record carries the canonical id");
        assert!(trashed.is_file(), "the trash log exists");
        fs::remove_dir_all(&vault.root).ok();
    }

    /// A delete addressed by the full stem still binds the caller's token to
    /// the current bytes: a canonical-keyed write that lands a newer state
    /// is never silently deleted. The stem spelling changes which key the
    /// delete holds, never what the token protects.
    #[test]
    fn delete_by_the_full_slug_stem_binds_the_token_to_the_current_bytes() {
        let (vault, issue, live, full_stem) = slugged_issue("delete-token");
        let stale = issue.version();
        let mut writer = issue;
        writer.title = "Renamed probe".to_string();
        write_issue_checked(&vault, &writer, &stale).expect("the newer state lands");
        let error = delete_issue_checked(&vault, &full_stem, &stale)
            .expect_err("a stale token must not delete the newer state");
        assert!(matches!(error, IssueError::Precondition(_)), "{error:?}");
        assert!(live.exists(), "the newer state survives the refused delete");
        assert_eq!(
            read_issue(&vault, &writer.id).unwrap().title,
            "Renamed probe"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The checked delete revalidates the frontmatter id under the key it
    /// acquired: a file whose id changes between the pre-lock read and the
    /// under-lock re-read is refused loudly, never deleted under a key that
    /// does not cover it.
    ///
    /// The strip: drop the equality check and the delete reaches the token
    /// gate instead, reporting a stale token rather than the change.
    #[test]
    fn delete_refuses_a_file_whose_frontmatter_id_changed_under_the_key() {
        use std::sync::mpsc;
        use std::time::Duration;
        let (vault, issue, live, _full_stem) = slugged_issue("delete-identity");
        let token = issue.version();
        let hold = crate::edit_batch::lock_issue(&vault, &issue.id).unwrap();
        let root = vault.root.clone();
        let reference = issue.id.clone();
        let (sender, receiver) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let vault = crate::vault::Vault::discover(&root).expect("the vault re-discovers");
            let _ = sender.send(delete_issue_checked(&vault, &reference, &token));
        });
        // The pre-lock read and parse happen before the lock, so a sleep
        // leaves the delete blocked on the held key with the first read's id
        // in hand.
        std::thread::sleep(Duration::from_millis(400));
        let text = fs::read_to_string(&live).unwrap();
        let mut rewritten = parse_issue(&live.display().to_string(), &text).unwrap();
        rewritten.id = "NASK-different".to_string();
        crate::edit_batch::write_atomic(&live, &render_issue(&rewritten)).unwrap();
        drop(hold);
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Err(IssueError::IdentityChanged {
                expected, found, ..
            })) => {
                assert_eq!(expected, issue.id);
                assert_eq!(found, "NASK-different");
            }
            Ok(other) => panic!("the delete must refuse the changed id: {other:?}"),
            Err(error) => panic!("the delete did not report: {error}"),
        }
        handle.join().expect("the delete thread joins");
        assert!(live.exists(), "the refusal removes nothing");
        fs::remove_dir_all(&vault.root).ok();
    }

    /// Restore needs no canonical-key strip control, and this row proves
    /// why: the trash fold matches records by exact id, so a full
    /// `<ID>-<slug>` spelling resolves no record and mutates nothing, and
    /// every restore that can mutate holds exactly the record's id.
    #[test]
    fn restore_resolves_a_trash_record_by_id_only() {
        let (vault, issue, live, full_stem) = slugged_issue("restore-proof");
        delete_issue_checked(&vault, &issue.id, &issue.version()).expect("the delete lands");
        assert!(!live.exists(), "the issue is trashed");
        let error = restore_issue(&vault, &full_stem)
            .expect_err("the stem names no trash record, so it mutates nothing");
        assert!(matches!(error, IssueError::NotFound(_)), "{error:?}");
        assert!(!live.exists(), "the refused restore writes nothing");
        restore_issue(&vault, &issue.id).expect("the id restores");
        assert!(live.exists(), "the record is resurrected at its path");
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    #[test]
    fn empty_overlay_skips_the_alias_lookup() {
        let overlay = TreeOverlay::default();
        let path = Path::new("/vault/docs/moved.md");
        let before = overlay_key_probes();
        assert_eq!(overlay.origin(path), path);
        assert!(!overlay.is_removed(path));
        assert_eq!(
            overlay_key_probes(),
            before,
            "an empty overlay answers origin and removal without canonicalising"
        );
    }

    #[test]
    fn non_empty_overlay_still_canonicalises_alias_lookups() {
        let mut overlay = TreeOverlay::default();
        overlay.land(
            Path::new("/vault/docs/knowledge/a.md"),
            Path::new("/vault/docs/planning/a.md"),
        );
        let before = overlay_key_probes();
        let origin = overlay.origin(Path::new("/vault/docs/planning/a.md"));
        assert_eq!(origin, Path::new("/vault/docs/knowledge/a.md"));
        assert!(overlay.is_removed(Path::new("/vault/docs/knowledge/a.md")));
        assert!(
            overlay_key_probes() > before,
            "a non-empty overlay still canonicalises its alias lookups"
        );
    }
}
