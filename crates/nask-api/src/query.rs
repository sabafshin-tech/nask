//! Ranked-search result DTOs shared by the whole-vault `search` (whose
//! `scope` param carries the doc/issue corpora) and the CLI query verbs.

use serde::Serialize;

/// One ranked search hit.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct QueryHit {
    /// Path relative to the vault root, e.g. `docs/adopt-zfs.md`, or
    /// `issues/.archive/closed.jsonl#<id>` for an archived closed issue.
    pub path: String,
    /// Frontmatter `title`, falling back to the file stem.
    pub title: String,
    /// Frontmatter `type`, or `doc` / `issue` inferred from the
    /// containing directory.
    pub doc_type: String,
    /// Frontmatter `status`, when present; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Whether the hit is a compacted (archived) issue record rather
    /// than a markdown file; omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub archived: bool,
}

/// Result of the `search` tool (any scope) and the CLI query verbs.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct QueryResult {
    /// Hits ranked by relevance, highest relevance first.
    pub hits: Vec<QueryHit>,
    /// The applied result limit: at most `limit` hits are returned.
    pub limit: usize,
    /// Whether more matches exist than the returned hits (`total` exceeds
    /// the returned hit count).
    pub truncated: bool,
    /// The match count before the limit.
    pub total: usize,
}
