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
    /// Frontmatter `status`, when present.
    pub status: Option<String>,
    /// Whether the hit is a compacted (archived) issue record rather
    /// than a markdown file.
    pub archived: bool,
    /// BM25-style relevance score.
    pub score: f32,
}

/// Result of the `search` tool (any scope) and the CLI query verbs.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct QueryResult {
    /// Hits ranked by relevance, highest score first.
    pub hits: Vec<QueryHit>,
}
