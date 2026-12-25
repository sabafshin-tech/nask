// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Issue-domain result DTOs (`issue_*` tools / `nask issue *` commands).
//!
//! The subtask toggle is an op of `issue_update`. The
//! [`IssueListResult`] envelope is the CLI `--json` face of the listing
//! (the MCP face is the unified `list` tool's issue and ready arms; the
//! envelope keeps `issue list --json` byte-stable).

use serde::Serialize;

use nask_core::issue::Priority;

/// `skip_serializing_if` helper: the unassigned priority is the default.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires fn(&Priority) -> bool"
)]
const fn is_priority_unassigned(priority: &Priority) -> bool {
    matches!(priority, Priority::PriorityUnassigned)
}

/// An issue's summary fields.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct IssueSummary {
    /// Issue id.
    pub id: String,
    /// Issue title.
    pub title: String,
    /// Issue type (frontmatter `type`; mandatory).
    pub r#type: String,
    /// Parent issue id, when the issue declares a `parent` link;
    /// omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// How many issues link to this one as their parent (computed at
    /// read time; never stored).
    pub child_count: usize,
    /// Children progress for `done_when_children_done` types
    /// (epic-style rollup: closed children over total children), present
    /// when the type rolls up and the issue has children; omitted when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<RollupProgress>,
    /// Lifecycle status: open, `in_progress`, blocked, deferred, closed.
    pub status: String,
    /// Relative prioritisation: `High`, `Medium`, `Low`, or
    /// `PriorityUnassigned` (the default, omitted).
    #[serde(default, skip_serializing_if = "is_priority_unassigned")]
    pub priority: Priority,
    /// Labels; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// RFC3339 creation time.
    pub created_at: String,
    /// RFC3339 last-update time.
    pub updated_at: String,
    /// Subtask rollup (done/total), present when the issue has a
    /// `## Subtasks` section with checklist items (computed at read
    /// time; never stored); omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtasks: Option<SubtaskRollup>,
    /// SHA-256 version token of the issue's current rendered bytes
    /// — for a mutation result this is
    /// the token of the persisted state, so the agent can thread it
    /// into the next mutating call without re-reading the body.
    pub version: String,
    /// The artifact findings of the create/update, as bounded structured
    /// warnings (the cheap set: schema, conformance, and markdown
    /// rules). Omitted when empty so `issue list --json` bytes stay
    /// stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<nask_core::warning::Warning>,
    /// Total warnings before truncation; omitted when there are none.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub warnings_count: usize,
    /// Whether [`Self::warnings`] was truncated to the cap; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub warnings_truncated: bool,
}

impl IssueSummary {
    /// Assign a bounded warning set onto the payload companions.
    pub fn set_warnings(&mut self, bounded: nask_core::warning::BoundedWarnings) {
        self.warnings = bounded.warnings;
        self.warnings_count = bounded.count;
        self.warnings_truncated = bounded.truncated;
    }
}

/// The children progress of a `done_when_children_done` issue type
/// computed at read time.
#[derive(Debug, Clone, Copy, Serialize, schemars::JsonSchema)]
pub struct RollupProgress {
    /// Number of closed children.
    pub done: usize,
    /// Number of children.
    pub total: usize,
}

/// The subtask rollup of an issue, computed at read time.
#[derive(Debug, Clone, Copy, Serialize, schemars::JsonSchema)]
pub struct SubtaskRollup {
    /// Number of checked items (`- [x]`).
    pub done: usize,
    /// Number of checkbox items in the `## Subtasks` section.
    pub total: usize,
}

/// The CLI `--json` face of the issue listing (the MCP face is the
/// unified `list` tool's issue and ready arms; this envelope stays so
/// `issue list --json` is byte-stable). Carries the same `limit`,
/// `offset`, and `total` page fields as the MCP result: the CLI listing
/// has no offset, so `offset` is 0 and `limit` is the effective window
/// size (equal to `total` when no `--limit` is given).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct IssueListResult {
    /// Issues sorted by path.
    pub issues: Vec<IssueSummary>,
    /// The applied window and the pre-window total.
    #[serde(flatten)]
    pub page: crate::list::PageInfo,
}

/// Result of the CLI `issue links` leaf — the same payload the `read`
/// tool's `commits` view serves on the wire.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct IssueLinksResult {
    /// The queried issue id.
    pub id: String,
    /// Commits whose messages reference this issue, newest first.
    pub commits: Vec<nask_core::git_links::LinkedCommit>,
    /// True when the commit walk stopped at `git_links.max_commits`
    /// before exhausting history — `commits` may be incomplete.
    pub truncated: bool,
}

/// Result of `issue archive`: the operator compaction of
/// closed issue markdown files into the JSONL closed archive.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct IssueArchiveResult {
    /// Ids compacted into the closed archive (for a dry run: the ids that
    /// would be compacted).
    pub archived: Vec<String>,
    /// Named ids already archived (no live markdown file) — idempotent
    /// no-ops; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_archived: Vec<String>,
    /// Whether this was a dry run (nothing written); omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub dry_run: bool,
}
