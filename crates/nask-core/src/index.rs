//! Derived full-text index (tantivy), stored in `.nask/index/`.
//!
//! Contract: full-text + frontmatter-filtered search; index is derived and
//! rebuildable — never the source of truth. No embeddings.
//!
//! Schema (fields): `path` (STORED, indexed string, relative to the vault
//! root — the register key for a registered file), `title` (STORED+TEXT),
//! `doc_type` (STORED string — frontmatter `type` for docs, the register
//! entry's declared type for a registered file, or `issue` for issue
//! files whose frontmatter `type` is the issue type, not a doc type), `status` (STORED
//! string, from frontmatter when present), `tags` (STORED string, one
//! term per tag — docs' `tags` and issues' `labels` frontmatter), `body` (TEXT), `archived` (STORED string — `"true"` for
//! documents indexed from the JSONL archive). Issues live under
//! `issues/`, docs under `docs/`, and every file the `managed_paths:`
//! register resolves outside both trees; `.trash/` and `templates/` are
//! skipped. Archived closed
//! issues are indexed from `issues/.archive/closed.jsonl`
//! with path `issues/.archive/closed.jsonl#<id>` — compacted issues
//! stay full-text searchable. Trash records are not indexed (deleted
//! issues leave search). A document that fails to parse is skipped and
//! reported in the [`BuildReport`] — one malformed file must not brick
//! search for the whole vault.
//!
//! Staleness: the index records a `SourceSnapshot` — an aggregate
//! fingerprint per top-level source directory (file count, size sum,
//! latest file mtime, latest directory mtime), one mtime+size entry per
//! registered file, one entry per archive log and the schema mtime;
//! [`needs_rebuild`] compares it against the current sources, so new,
//! changed, and trashed files — and a changed, added or removed registered
//! file — are picked up on the next query. The fingerprint costs ONE stat
//! per markdown file (mtime+size from one `metadata` (stat) per file; only
//! the file type comes from the readdir entry), one stat per directory, and
//! a constant handful of path resolutions per tree — the storage
//! comparison forms are built once per tree, then every entry is compared
//! lexically — so a 100k-file vault
//! short-circuits in ~100k syscalls and an O(1) compare instead of a
//! two-stat-per-file walk plus a 100k-entry snapshot parse. Each archive
//! log file is ONE snapshot entry (mtime+size of the whole log), never a
//! per-line stat-walk.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_yaml::Value as YamlValue;
use tantivy::collector::TopDocs;
use tantivy::query::{AllQuery, BooleanQuery, Occur, Query, QueryParser, TermQuery};
use tantivy::schema::{
    Field, IndexRecordOption, NumericOptions, STORED, STRING, Schema, TEXT, TextFieldIndexing,
    Value as TantivyValue,
};
use tantivy::{TantivyDocument, TantivyError, Term};
use thiserror::Error;

use crate::parse::{Document, ParseError};
use crate::schema::EnumField;
use crate::vault::Vault;

/// The doc type recorded for files under `issues/`.
const ISSUE_TYPE: &str = "issue";
/// The doc type recorded for files under `docs/` with no frontmatter
/// `type`.
const DOC_TYPE: &str = "doc";

/// The snapshot file recording the sources the index was built from.
const SNAPSHOT_FILE: &str = "snapshot.json";

/// Prefix for parked index siblings; the build sweep recognises stale
/// parked directories by this prefix.
const PARKED_INDEX_PREFIX: &str = "index-trash-";

/// Total removal attempts allowed when parking the predecessor fails. Three
/// attempts let a one-shot late entry resolve without sleeping while
/// keeping a persistent creator bounded.
const MAX_REMOVE_ATTEMPTS: usize = 3;

/// Distinguishes parked directories created by the same process across
/// rebuilds.
static PARKED_INDEX_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Completed rebuild-from-scratch builds, keyed by the vault's index
/// directory (test observability). `#[doc(hidden)]` and not a
/// public contract — the single-flight regression tests assert "exactly
/// one rebuild per stale fan-out" by reading the per-vault delta, which
/// stays exact even while other vaults (and parallel test threads) build
/// concurrently.
///
/// Relaxed semantics: the map is test observability, never a
/// synchronization point — waiters coordinate through the flock and the
/// fingerprint double-check, never through this counter.
#[doc(hidden)]
pub static INDEX_BUILD_COUNTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Count one completed build of `vault`'s index (test observability).
fn count_build(vault: &Vault) {
    let mut counts = INDEX_BUILD_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    counts
        .entry(vault.index_dir())
        .and_modify(|count| *count += 1)
        .or_insert(1);
}

/// How many completed index builds this process has performed on
/// `vault` (test observability — see [`INDEX_BUILD_COUNTS`]).
#[doc(hidden)]
#[must_use]
pub fn index_build_count(vault: &Vault) -> u64 {
    INDEX_BUILD_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&vault.index_dir())
        .copied()
        .unwrap_or(0)
}

/// Bump when the snapshot format changes. Version 3: the per-file
/// `(path, mtime, size)` list became an aggregate per-directory
/// fingerprint (`file_count`, size sum, latest file mtime, latest dir
/// mtime) plus the schema mtime and one entry per archive log — staleness
/// is a handful-of-entries O(1) compare instead of a per-file stat walk
/// plus a 100k-entry snapshot parse on every query. Old
/// snapshots mismatch, so the index rebuilds with the new format.
/// Version 4: the schema gained the `issue_type` field (issue frontmatter
/// `type`), so indexes built by older nask versions are unusable until
/// rebuilt — the bump forces that rebuild on the next query.
/// Version 5: the schema gained `headings`, `link_targets`, and
/// `codeblock_langs` STRING fields for structure-aware query.
/// Version 6: the `tags` field became multi-valued (one term per tag)
/// and aliases issues' `labels` frontmatter, so older
/// comma-joined indexes return wrong tag results until rebuilt — the
/// bump forces that rebuild on the next query.
/// Version 7: archived records whose id is live (reopened or
/// re-materialized issues) are excluded at index time, so
/// older indexes return stale archived duplicates until rebuilt.
/// Version 8: `headings`, `link_targets`, and `codeblock_langs` became
/// multi-valued (one term per value): older space/comma-joined indexes
/// return wrong results for
/// `heading:`/`links:`/`code:` queries until rebuilt. The field names
/// and options are unchanged and value cardinality is per-document —
/// invisible to `Index::open` and `fields_from` — so the old index
/// still opens; the snapshot-version bump is therefore the ONLY
/// mechanism forcing the rebuild, and without it an old index would
/// keep silently serving joined-string wrong results.
/// Version 9: the schema gained one ordinal field per declared issue
/// enum field (`issue_fields:` entries carrying a closed value set), so
/// a declared `severity`/`priority` is filterable and sortable. The
/// declared set is also part of the staleness fingerprint, so a
/// declaration change rebuilds without a version bump.
/// Version 10: `priority` is a STRING field (the named value) — the
/// retired numeric scale's u64 field is gone.
/// Version 11: `SourceSnapshot` gained the register's per-file entries (the
/// `managed_paths:` third source), so an index built before registered docs
/// were indexed reports stale on the missing field and rebuilds.
const SNAPSHOT_VERSION: u32 = 11;

/// Errors produced by index build, open, and search.
#[derive(Debug, Error)]
#[allow(clippy::module_name_repetitions)]
pub enum IndexError {
    /// An I/O error occurred.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A tantivy operation failed.
    #[error("tantivy error: {0}")]
    Tantivy(#[from] TantivyError),
    /// The user query could not be parsed.
    #[error("invalid query: {0}")]
    InvalidQuery(#[from] tantivy::query::QueryParserError),
    /// A source document failed to parse.
    #[error("parse error: {0}")]
    Parse(#[from] ParseError),
    /// The archive records could not be read (delegated from `issue.rs`;
    /// boxed because `IssueError` already embeds `IndexError`).
    #[error("issue error: {0}")]
    Issue(#[from] Box<crate::issue::IssueError>),
    /// The vault root or `.nask/` directory does not exist.
    #[error("nask vault unavailable (no .nask/ directory)")]
    VaultUnavailable,
    /// The vault's declared-field configuration could not be read.
    #[error("config error: {0}")]
    Config(String),
    /// The result limit must be at least 1.
    #[error("limit must be >= 1")]
    InvalidLimit,
    /// The source snapshot could not be serialized.
    #[error("snapshot error: {0}")]
    Snapshot(#[from] serde_yaml::Error),
}

/// The outcome of an index build: every source file that was skipped
/// because it could not be parsed, with the parse error attached.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct BuildReport {
    /// `(path, reason)` pairs for source files skipped during the build.
    pub skipped: Vec<(PathBuf, String)>,
}

impl BuildReport {
    /// Whether every source document was indexed.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.skipped.is_empty()
    }
}

/// The source fingerprint the index was built from.
///
/// Aggregate by top-level source directory, plus one entry per archive
/// log and the schema mtime: a warm `needs_rebuild` reads a handful of
/// entries and compares them O(1), instead of walking and parsing a
/// per-file list on every query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SourceSnapshot {
    /// [`SNAPSHOT_VERSION`] — a mismatch forces a rebuild.
    version: u32,
    /// The mtime of `.nask/schema.yaml`: a schema change rebuilds.
    schema_mtime_ns: u128,
    /// The declared issue enum fields the index was built for, sorted by
    /// name. The declared set is part of the index schema, so a
    /// declaration change — a new field, a reordered or extended value
    /// set — must move the fingerprint and force the rebuild.
    declared: Vec<DeclaredFingerprint>,
    /// The JSONL archive logs — one entry per log file (mtime+size),
    /// never a per-line walk.
    archive: Vec<SnapshotEntry>,
    /// Per top-level source directory (`docs/`, `issues/`), sorted by
    /// path; a directory that does not exist is recorded with zeros.
    dirs: Vec<DirFingerprint>,
    /// One entry per registered file — the register key and the file's
    /// mtime+size — sorted by path. A changed, added or removed registered
    /// file, and a register entry joining or leaving, move the fingerprint
    /// exactly as a tree change does.
    registered: Vec<SnapshotEntry>,
}

/// One declared enum field's fingerprint: its name and its ordered value
/// set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DeclaredFingerprint {
    name: String,
    values: Vec<String>,
}

/// One aggregate staleness fingerprint of a top-level source directory
/// tree: file count and byte sum, plus the latest file mtime and the
/// latest directory mtime across the tree.
///
/// File type comes from the readdir entry (no syscall on Linux); mtime
/// and size come from ONE `metadata` per file; directories get one
/// `metadata` each — the old per-file walk stat'ed each entry twice. The
/// storage comparison forms are built once per tree, so the exclusion costs
/// no resolution per entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DirFingerprint {
    /// Vault-root-relative directory path, e.g. `docs` or `issues`.
    path: String,
    /// Indexable markdown files under the tree (`.trash/` and
    /// `.archive/` excluded). New, deleted, moved, and trashed files
    /// change the count.
    file_count: u64,
    /// Sum of the file sizes: an edit that keeps the count and rewinds
    /// the mtime still changes the byte total.
    sum_size: u64,
    /// Latest file mtime in the tree: an in-place content edit bumps it
    /// (directory mtimes do not move on in-place writes).
    latest_mtime_ns: u128,
    /// Latest directory mtime in the tree: a file create/delete/rename at
    /// any depth bumps it, even when the touched files' mtimes were
    /// rewound (git checkout / `tar -x` restore patterns).
    dir_mtime_ns: u128,
}

/// One archive log's fingerprint: vault-root-relative path, mtime in
/// nanoseconds since the epoch, and byte size. A whole JSONL log is ONE
/// entry — one append means one rebuild, never a per-line walk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SnapshotEntry {
    path: String,
    mtime_ns: u128,
    size: u64,
}

/// The document universe a search is scoped to.
///
/// Docs are indexed under their frontmatter `type` (falling back to
/// `doc`); every issue file — and every archived issue record — is
/// indexed under the constant `issue` type. `Docs` therefore excludes
/// anything indexed as `issue`, and `Issues` requires it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchScope {
    /// Docs and issues together — the whole vault.
    #[default]
    All,
    /// Only docs (anything not indexed as `issue`).
    Docs,
    /// Only issues (indexed under the constant `issue` type).
    Issues,
}

/// One ranked search result. `path` is relative to the vault root.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    /// Path relative to the vault root, e.g. `docs/searchable-adr.md`, or
    /// `issues/.archive/closed.jsonl#<id>` for an archived closed issue.
    pub path: PathBuf,
    /// Frontmatter `title`, falling back to the file stem.
    pub title: String,
    /// Frontmatter `type`, or `doc` / `issue` inferred from the
    /// containing directory.
    pub doc_type: String,
    /// Frontmatter `status`, when present.
    pub status: Option<String>,
    /// Whether the document was indexed from the JSONL archive (a
    /// compacted closed issue) rather than a markdown file.
    pub archived: bool,
    /// BM25-style relevance score from tantivy.
    pub score: f32,
}

/// A built, open full-text index. Cheap to construct; the underlying
/// tantivy index is opened lazily on demand.
#[derive(Debug)]
#[allow(clippy::module_name_repetitions)]
pub struct Index {
    /// The underlying tantivy index. Exposed for tests and the query
    /// compiler to access the schema fields directly.
    pub tantivy_index: tantivy::Index,
    /// The field handles of this index's schema.
    pub fields: IndexFields,
}

/// The field handles of the index schema.
#[derive(Debug)]
pub struct IndexFields {
    /// Path relative to vault root (STORED, STRING).
    pub path: Field,
    /// Document title from frontmatter (STORED, TEXT, `en_stem`).
    pub title: Field,
    /// Doc type: frontmatter `type` for docs, `issue` for issues (STORED, STRING).
    pub doc_type: Field,
    /// Frontmatter `type` of issue files (the issue type: task, bug,
    /// ...) — empty for docs, whose frontmatter `type` lives in
    /// `doc_type`. This is what `issue query --type` filters on.
    pub issue_type: Field,
    /// Frontmatter `status` (STORED, STRING).
    pub status: Field,
    /// Frontmatter `tags` (docs) and `labels` (issues), one term per
    /// tag — multi-valued (STORED, STRING). Comma-joining
    /// made 2+ tag docs unreachable by per-tag queries.
    pub tags: Field,
    /// Full body text (TEXT, `en_stem`).
    pub body: Field,
    /// Whether the document was indexed from the archive (STORED, STRING: "true" or empty).
    pub archived: Field,
    /// All heading titles, one term per heading (STRING, indexed,
    /// multi-valued; space-joined through schema v7). Schema v5
    /// unlocked `heading:` / `section:` queries.
    pub headings: Field,
    /// Wikilink targets, one term per target (STRING, indexed,
    /// multi-valued; comma-joined through schema v7). Schema v5
    /// unlocked `links:` queries.
    pub link_targets: Field,
    /// Code-block languages, one term per block (STRING, indexed,
    /// multi-valued; comma-joined through schema v7). Schema v5
    /// unlocked `code:` / `codeblock:` queries.
    pub codeblock_langs: Field,
    /// Frontmatter `id` (STRING, indexed). Schema v5 unlocks
    /// `id:` exact-match queries.
    pub id: Field,
    /// Frontmatter `priority` (STRING, indexed, stored): the named value,
    /// exact-match. The declared ordinal field carries the rank, so a
    /// declared `priority` filters and sorts by rank.
    pub priority: Field,
    /// The declared issue enum fields (`issue_fields:` entries carrying
    /// a closed value set), keyed by field name. Schema v9: each maps to
    /// its ordinal field, so a declared `severity`/`priority` is
    /// filterable by value and sortable by rank.
    pub declared: BTreeMap<String, DeclaredField>,
}

/// One declared issue enum field in the index: the ordinal field handle
/// and the declared value set the query compiler resolves a value
/// against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredField {
    /// The u64 field holding the value's rank (declaration order, first
    /// = highest).
    pub ordinal: Field,
    /// The declared values in declaration order (first = highest).
    pub values: Vec<String>,
}

impl DeclaredField {
    /// The rank of `value`, or `None` when it is not a member of the
    /// declared set.
    #[must_use]
    pub fn rank(&self, value: &str) -> Option<u64> {
        crate::schema::enum_rank(&self.values, value)
    }
}

impl Index {
    /// Open the index of `vault`, or `None` when it has not been built.
    ///
    /// An index whose schema does not match this nask version (e.g. built
    /// before the `archived` field, or before a declared enum field was
    /// added to the vault) is treated as not built: it is unusable, not
    /// corrupt, and `needs_rebuild` (the snapshot version bump and the
    /// declared-field fingerprint) rebuilds it on the next query.
    ///
    /// # Errors
    ///
    /// [`IndexError::Tantivy`] when the existing index cannot be opened;
    /// [`IndexError::Config`] when the vault's declared-field
    /// configuration cannot be read.
    pub fn open(vault: &Vault) -> Result<Option<Index>, IndexError> {
        if !vault.index_dir().join("meta.json").is_file() {
            return Ok(None);
        }
        let declared = vault
            .declared_enum_fields()
            .map_err(|error| IndexError::Config(error.to_string()))?;
        let tantivy_index = tantivy::Index::open_in_dir(vault.index_dir())?;
        let Ok(fields) = fields_from(&tantivy_index.schema(), &declared) else {
            return Ok(None);
        };
        Ok(Some(Index {
            tantivy_index,
            fields,
        }))
    }
    /// The whole-vault search: `doc_type` and `status` term filters,
    /// capped at `limit` results. Equivalent to
    /// [`search_scoped`](Self::search_scoped) with [`SearchScope::All`].
    ///
    /// An empty query matches every document (filter-only search).
    /// Results are ranked by relevance, highest score first.
    ///
    /// # Deprecated
    ///
    /// Use [`crate::query::parse_query`] +
    /// [`crate::query::compile_query`] with scope filters instead.
    /// This method is kept for test compatibility.
    ///
    /// # Errors
    ///
    /// [`IndexError::InvalidQuery`] when the query text cannot be parsed;
    /// [`IndexError::Tantivy`] on search failures.
    #[deprecated(
        since = "0.1.0",
        note = "Use `nask_core::query::parse_query` + `nask_core::query::compile_query` directly"
    )]
    #[allow(deprecated)] // calls deprecated search_scoped internally
    pub fn search(
        &self,
        query: &str,
        doc_type: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, IndexError> {
        self.search_scoped(query, SearchScope::All, doc_type, None, status, limit)
    }

    /// Scope the search to [`SearchScope::Docs`] or
    /// [`SearchScope::Issues`] (or keep the whole vault with `All`), with
    /// `doc_type`, `issue_type`, and `status` term filters, capped at
    /// `limit` results.
    ///
    /// `doc_type` filters the `doc_type` field (docs' frontmatter type,
    /// or the constant `issue`); `issue_type` filters the `issue_type`
    /// field (issues' frontmatter type — the issue type like `task` or
    /// `bug`). Callers pass the filter matching their scope: `docs query
    /// --type` uses `doc_type`, `issue query --type` uses `issue_type`.
    ///
    /// An empty query matches every document in scope (filter-only
    /// search). Results are ranked by relevance, highest score first.
    ///
    /// # Deprecated
    ///
    /// Use [`crate::query::parse_query`] +
    /// [`crate::query::compile_query`] with scope filters instead.
    /// This method is kept for test compatibility.
    ///
    /// # Errors
    ///
    /// [`IndexError::InvalidQuery`] when the query text cannot be parsed;
    /// [`IndexError::Tantivy`] on search failures.
    #[deprecated(
        since = "0.1.0",
        note = "Use `nask_core::query::parse_query` + `nask_core::query::compile_query` directly"
    )]
    pub fn search_scoped(
        &self,
        query: &str,
        scope: SearchScope,
        doc_type: Option<&str>,
        issue_type: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, IndexError> {
        if limit == 0 {
            return Err(IndexError::InvalidLimit);
        }
        let reader = self.tantivy_index.reader()?;
        let searcher = reader.searcher();

        let base: Box<dyn Query> = if query.trim().is_empty() {
            Box::new(AllQuery)
        } else {
            let parser = QueryParser::for_index(
                &self.tantivy_index,
                vec![self.fields.body, self.fields.title],
            );
            parser.parse_query(query)?
        };

        let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(Occur::Must, base)];
        match scope {
            SearchScope::All => {}
            SearchScope::Docs => clauses.push((
                Occur::MustNot,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.doc_type, ISSUE_TYPE),
                    IndexRecordOption::Basic,
                )),
            )),
            SearchScope::Issues => clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.doc_type, ISSUE_TYPE),
                    IndexRecordOption::Basic,
                )),
            )),
        }
        if let Some(doc_type) = doc_type {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.doc_type, doc_type),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        if let Some(issue_type) = issue_type {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.issue_type, issue_type),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        if let Some(status) = status {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.status, status),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        let query = BooleanQuery::new(clauses);

        // `TopDocs` itself is not a `Collector`; call `order_by_score`
        // to get the score-ordered collector.
        let top = searcher.search(&query, &TopDocs::with_limit(limit).order_by_score())?;
        let mut hits = Vec::with_capacity(top.len());
        for (score, doc_address) in top {
            let doc: TantivyDocument = searcher.doc(doc_address)?;
            hits.push(SearchHit {
                path: PathBuf::from(stored(&doc, self.fields.path)),
                title: stored(&doc, self.fields.title),
                doc_type: stored(&doc, self.fields.doc_type),
                status: stored_opt(&doc, self.fields.status),
                archived: stored(&doc, self.fields.archived) == "true",
                score,
            });
        }
        Ok(hits)
    }

    /// The number of documents in the index.
    #[must_use]
    pub fn doc_count(&self) -> u64 {
        self.tantivy_index
            .reader()
            .map_or(0, |reader| reader.searcher().num_docs())
    }
}

/// Rebuild the index from scratch (derived, idempotent), FORCING the
/// rebuild even when [`needs_rebuild`] already reports a fresh index —
/// `nask doctor --fix` is the caller of record; callers that only want a
/// stale index refreshed go through [`rebuild_per_policy`]. Source
/// documents that fail to parse are skipped and reported in the returned
/// [`BuildReport`] — the rest of the vault stays searchable. After a
/// successful build the source snapshot is recorded so [`needs_rebuild`]
/// can detect later changes.
///
/// The whole critical section (remove the index directory → create →
/// writer → commit → snapshot) is serialized across ALL processes on the
/// vault under the `.nask/locks/` index-build flock — two
/// concurrent rebuilders would race tantivy's directory lock and crash
/// with `LockBusy` / killed-writer / missing meta.json.
///
/// # Errors
///
/// [`IndexError::VaultUnavailable`] when `vault` has no `.nask/`
/// directory; [`IndexError::Io`] on lock or filesystem failures;
/// [`IndexError::Tantivy`] on index failures.
pub fn build(vault: &Vault) -> Result<BuildReport, IndexError> {
    if !vault.root.is_dir() || !vault.root.join(".nask").is_dir() {
        return Err(IndexError::VaultUnavailable);
    }
    let _flock = crate::edit_batch::lock_index_build(vault)?;
    build_unlocked(vault)
}

/// A predecessor index directory parked aside during replacement, deleted
/// best-effort after the rebuild succeeds.
struct ParkedIndexDir(Option<PathBuf>);

impl ParkedIndexDir {
    /// Sweep stale parked siblings, then replace the canonical index
    /// directory: rename it aside when possible, or fall back to bounded
    /// removal when the rename fails.
    ///
    /// # Errors
    ///
    /// [`IndexError::Io`] when the rename fails and the bounded fallback
    /// removal fails.
    fn replace(index_dir: &Path) -> Result<Self, IndexError> {
        sweep_parked_index_dirs(index_dir);
        if !index_dir.exists() {
            return Ok(Self(None));
        }
        let parked = parked_index_path(index_dir);
        let parked = replace_index_dir_with(
            index_dir,
            &parked,
            |canonical, destination| fs::rename(canonical, destination),
            |canonical| fs::remove_dir_all(canonical),
        )?;
        Ok(Self(parked))
    }

    /// Delete the parked tree best-effort with a single attempt; errors are
    /// ignored because the next build's sweep reclaims any leftover.
    fn discard(self) {
        if let Some(path) = self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// Remove stale parked index siblings left behind by earlier replacements.
/// Every error is ignored: parked trees are derived state and a failed
/// cleanup must never fail a build; leftovers are retried on the next
/// sweep.
fn sweep_parked_index_dirs(index_dir: &Path) {
    let Some(parent) = index_dir.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let is_parked = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(PARKED_INDEX_PREFIX));
        if is_parked {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The unique sibling path used to park the canonical index directory. The
/// process id separates processes and the counter separates rebuilds within
/// one process; the same parent directory keeps the rename atomic.
fn parked_index_path(index_dir: &Path) -> PathBuf {
    let counter = PARKED_INDEX_COUNTER.fetch_add(1, Ordering::Relaxed);
    index_dir.with_file_name(format!(
        "{PARKED_INDEX_PREFIX}{}-{counter}",
        std::process::id()
    ))
}

/// Replace `index_dir` with the supplied filesystem operations. A successful
/// rename parks the predecessor at `parked`; a rename failure falls back to
/// removing the canonical directory in place, bounded to
/// [`MAX_REMOVE_ATTEMPTS`] attempts and retrying only
/// [`std::io::ErrorKind::DirectoryNotEmpty`]. A
/// [`std::io::ErrorKind::NotFound`] removal counts as success; any other
/// removal error propagates immediately.
///
/// # Errors
///
/// [`IndexError::Io`] when the fallback removal fails with any error other
/// than `NotFound` after the retry bound for `DirectoryNotEmpty`.
fn replace_index_dir_with<R, D>(
    index_dir: &Path,
    parked: &Path,
    rename: R,
    mut remove_dir_all: D,
) -> Result<Option<PathBuf>, IndexError>
where
    R: FnOnce(&Path, &Path) -> std::io::Result<()>,
    D: FnMut(&Path) -> std::io::Result<()>,
{
    if rename(index_dir, parked).is_ok() {
        return Ok(Some(parked.to_path_buf()));
    }
    // A failed rename leaves the canonical tree intact; the fallback removal
    // carries the reported failure, matching the build's existing I/O error
    // class, so the interim rename error is discarded.
    //
    // A late entry can land between removal's unlink sweep and its final
    // directory removal. Bounded retries let a one-shot creator resolve
    // without sleeping, while a persistent creator surfaces the error after
    // the bound.
    let mut attempts = 0;
    loop {
        attempts += 1;
        match remove_dir_all(index_dir) {
            Ok(()) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error)
                if error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                    && attempts < MAX_REMOVE_ATTEMPTS => {}
            Err(error) => return Err(IndexError::Io(error)),
        }
    }
}

/// The build body proper. The CALLER owns the index-build flock — the
/// directory replacement, tantivy create, writer, commit, and snapshot write
/// are one indivisible critical section, both in-process
/// (the MCP server's tokio single-flight lock) and cross-process (the
/// flock above).
///
/// The source snapshot is fingerprinted BEFORE the sources are walked:
/// the index is a point-in-time view, and recording the CURRENT state at
/// commit time instead would silently absorb a write that landed
/// mid-build — [`needs_rebuild`] would then report fresh despite the
/// index missing that write, breaking the monotone catch-up contract
/// (the next search must always pick up a late write).
fn build_unlocked(vault: &Vault) -> Result<BuildReport, IndexError> {
    let declared = vault
        .declared_enum_fields()
        .map_err(|error| IndexError::Config(error.to_string()))?;
    let (schema, fields) = build_schema(&declared);
    let dir = vault.index_dir();
    let parked = ParkedIndexDir::replace(&dir)?;
    fs::create_dir_all(&dir)?;
    let snapshot = source_fingerprint(vault, &declared);
    let tantivy_index = tantivy::Index::create_in_dir(&dir, schema)?;
    let mut writer = tantivy_index.writer::<TantivyDocument>(50_000_000)?;

    let mut report = BuildReport::default();
    // Live issue ids: archived records for ids that still
    // have a markdown file are stale — the live file wins.
    let mut live_issue_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for path in markdown_files(vault, &vault.docs_dir())? {
        match Document::parse_file(&path) {
            Ok(document) => {
                writer.add_document(index_document(
                    vault,
                    &path,
                    &document,
                    DocumentType::DocsTree,
                    &fields,
                ))?;
            }
            Err(error) => report.skipped.push((path, error.to_string())),
        }
    }
    for path in markdown_files(vault, &vault.issues_dir())? {
        match Document::parse_file(&path) {
            // Issue files always index as doc_type `issue`: their
            // frontmatter `type` is the *issue type* (task, bug, ...),
            // not the doc type.
            Ok(document) => {
                // Live issue ids — an archived record whose
                // id still has a markdown file is stale (a reopened or
                // re-materialized issue); the live file wins.
                if let Some(id) = frontmatter_str(&document, "id") {
                    live_issue_ids.insert(id);
                }
                writer.add_document(index_document(
                    vault,
                    &path,
                    &document,
                    DocumentType::IssuesTree,
                    &fields,
                ))?;
            }
            Err(error) => report.skipped.push((path, error.to_string())),
        }
    }
    index_registered_documents(&mut writer, vault, &fields, &mut report)?;
    // Archived closed issues: every *effective* record of the
    // closed log becomes one document with path
    // `issues/.archive/closed.jsonl#<id>` and the `archived` marker, so
    // compacted issues stay full-text searchable and status-filterable.
    // Superseded lines are skipped (last-line-wins already
    // resolved them) and trash records are not indexed at all — deleted
    // issues leave search, matching their markdown counterpart.
    // A record whose id is live (reopened or
    // re-materialized) is excluded — the live markdown file wins, so
    // search never shows stale archived duplicates and status queries
    // reflect the live status only.
    // Archives may be global or per-project; report the
    // vault-relative path of the primary closed.jsonl.
    let archive_path = crate::archive::closed_archive_path(vault);
    let archive_relative = archive_path
        .strip_prefix(&vault.root)
        .unwrap_or(&archive_path)
        .display()
        .to_string();
    for issue in crate::archive::closed_effective_records(vault).map_err(Box::new)? {
        if live_issue_ids.contains(&issue.id) {
            continue;
        }
        let mut doc = TantivyDocument::default();
        doc.add_text(fields.path, format!("{archive_relative}#{}", issue.id));
        doc.add_text(fields.title, &issue.title);
        doc.add_text(fields.doc_type, ISSUE_TYPE);
        if !issue.r#type.is_empty() {
            doc.add_text(fields.issue_type, &issue.r#type);
        }
        doc.add_text(fields.status, issue.status.to_string());
        for label in &issue.labels {
            doc.add_text(fields.tags, label);
        }
        doc.add_text(fields.body, &issue.body);
        doc.add_text(fields.archived, "true");
        doc.add_text(fields.id, &issue.id);
        doc.add_text(fields.priority, issue.priority.to_string());
        // Schema v9: declared enum fields index as their rank, read from
        // the record's passthrough fields.
        for (name, declared) in &fields.declared {
            if let Some(value) = issue
                .extra
                .get(YamlValue::String(name.clone()))
                .and_then(YamlValue::as_str)
                && let Some(rank) = declared.rank(value)
            {
                doc.add_u64(declared.ordinal, rank);
            }
        }
        // Schema v8: structure-aware fields for archived
        // issues too — one term per value (multi-valued).
        for heading in heading_titles(&issue.body) {
            doc.add_text(fields.headings, heading);
        }
        for target in wikilink_targets(&issue.body) {
            doc.add_text(fields.link_targets, target);
        }
        for lang in codeblock_langs(&issue.body) {
            doc.add_text(fields.codeblock_langs, lang);
        }
        writer.add_document(doc)?;
    }
    writer.commit()?;
    write_snapshot(vault, snapshot)?;
    // Test observability: one entry per COMPLETED build of this
    // vault — the single-flight tests read the per-vault delta to
    // assert the 1-rebuild invariant.
    count_build(vault);
    parked.discard();
    Ok(report)
}

/// Index the register's explicit file list — the third scan source: a
/// registered file indexes with the entry's declared type, its derived
/// title, its register key as the path, and its body as usual. A register
/// key is its identity, so the file's own frontmatter (a loader finding
/// when present) is never the type. A file that does not parse is reported
/// in `report.skipped` and the rest of the vault stays searchable.
///
/// # Errors
///
/// [`IndexError::Tantivy`] when a document cannot be added to the writer.
fn index_registered_documents(
    writer: &mut tantivy::IndexWriter<TantivyDocument>,
    vault: &Vault,
    fields: &IndexFields,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    for (key, declared_type) in crate::target::resolvable_register_keys(vault) {
        let path = vault.root.join(&key);
        match Document::parse_file(&path) {
            Ok(document) => {
                writer.add_document(index_document(
                    vault,
                    &path,
                    &document,
                    DocumentType::Registered(&declared_type),
                    fields,
                ))?;
            }
            Err(error) => report.skipped.push((path, error.to_string())),
        }
    }
    Ok(())
}

/// Rebuild the index when it is missing or stale.
///
/// Returns the [`BuildReport`] of the rebuild — empty when the index was
/// already current. Exactly one rebuilder wins the race when several
/// processes (CLI, MCP server) find the same vault stale at the same
/// instant: the others wait on the index-build flock, re-check
/// staleness, and skip (single-flight).
///
/// # Errors
///
/// The errors of [`rebuild_per_policy`] with `auto = true`.
pub fn rebuild_if_needed(vault: &Vault) -> Result<BuildReport, IndexError> {
    rebuild_per_policy(vault, true)
}

/// Rebuild the index according to the vault's `index.auto` policy.
///
/// With auto-indexing on (the default) this is exactly
/// [`rebuild_if_needed`]. With auto-indexing off, a missing index is
/// still built on demand (search must work — a query needs an index),
/// but a stale index is left as-is for the caller to use with a warning
/// (the caller is expected to surface the staleness; `nask doctor`
/// reports the state and `doctor --fix` rebuilds explicitly).
///
/// The rebuild runs under the cross-process index-build flock with a
/// needs-rebuild re-check after acquisition: the first stale-path caller
/// rebuilds, the waiters see a fresh fingerprint and skip (the designed
/// single-flight).
///
/// # Errors
///
/// The errors of [`build`] and [`Index::open`].
pub fn rebuild_per_policy(vault: &Vault, auto: bool) -> Result<BuildReport, IndexError> {
    if !rebuild_pending(vault, auto)? {
        return Ok(BuildReport::default());
    }
    let _flock = crate::edit_batch::lock_index_build(vault)?;
    // Double-check after the flock: another process may have
    // rebuilt while this caller waited — the loser skips instead of
    // rebuilding redundantly.
    if !rebuild_pending(vault, auto)? {
        return Ok(BuildReport::default());
    }
    build_unlocked(vault)
}

/// Whether [`rebuild_per_policy`] for `auto` would rebuild right now —
/// the shared skip-probe that keeps the policy's skip
/// conditions in exactly one place: async callers probe it before
/// escalating to the single-flight lock, and [`rebuild_per_policy`]
/// re-probes under the flock.
///
/// # Errors
///
/// [`IndexError::Tantivy`] when `Index::open` fails while probing the
/// auto-indexing-off policy (the same open-fails-to-caller semantics the
/// policy always had).
pub fn rebuild_pending(vault: &Vault, auto: bool) -> Result<bool, IndexError> {
    if !needs_rebuild(vault) {
        return Ok(false);
    }
    Ok(auto || Index::open(vault)?.is_none())
}

/// Whether the vault's index is missing or stale relative to its sources.
///
/// The index is stale when no snapshot was recorded (missing index, or an
/// index built before snapshots existed), when the current source file
/// list does not match the snapshot (new, changed, or trashed docs
/// and issues), or when the vault's declared enum fields changed (the
/// declared set is part of the index schema). A vault whose declared-field
/// configuration cannot be read reports stale, so the rebuild surfaces
/// the configuration error.
#[must_use]
pub fn needs_rebuild(vault: &Vault) -> bool {
    let Ok(declared) = vault.declared_enum_fields() else {
        return true;
    };
    let Some(current) = source_fingerprint(vault, &declared) else {
        return true;
    };
    read_snapshot(vault).as_ref() != Some(&current)
}

/// The staleness fingerprint of every indexable source: per-top-level-dir
/// aggregates, the declared enum fields, one entry per archive log, and
/// the schema mtime. `None` when the sources cannot be enumerated (treat
/// as "rebuild needed").
///
/// The fingerprint costs ONE stat per markdown file (mtime+size come
/// from one `metadata` (stat) per file; only the file type comes from
/// the readdir entry), one stat per directory, and a constant handful of
/// path resolutions per tree (the storage comparison forms, built once) —
/// a 100k-file vault is ~100k syscalls and a handful of snapshot entries,
/// instead of the old per-file `(path, mtime, size)` list with two stats
/// per file and a 100k-entry snapshot parse on every query.
fn source_fingerprint(
    vault: &Vault,
    declared: &BTreeMap<String, EnumField>,
) -> Option<SourceSnapshot> {
    let mut dirs = Vec::with_capacity(2);
    for dir in [vault.docs_dir(), vault.issues_dir()] {
        dirs.push(dir_fingerprint(vault, &dir)?);
    }
    dirs.sort_by(|a, b| a.path.cmp(&b.path));

    // The third source: one stat per registered file. The register key is
    // the document's path, so the entry reads exactly as an archive log's
    // whole-file entry does.
    let mut registered = Vec::new();
    for (key, _) in crate::target::resolvable_register_keys(vault) {
        let path = vault.root.join(&key);
        let Ok(metadata) = fs::metadata(&path) else {
            // Vanished between the resolvability check and the stat — the
            // next query re-resolves the register.
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) else {
            continue;
        };
        registered.push(SnapshotEntry {
            path: key,
            mtime_ns: duration.as_nanos(),
            size: metadata.len(),
        });
    }
    registered.sort_by(|a, b| a.path.cmp(&b.path));

    let declared_fingerprint: Vec<DeclaredFingerprint> = declared
        .iter()
        .map(|(name, field)| DeclaredFingerprint {
            name: name.clone(),
            values: field.values().to_vec(),
        })
        .collect();

    let mut archive = Vec::new();
    for path in crate::archive::all_archive_paths(vault) {
        if !path.is_file() {
            continue;
        }
        let metadata = fs::metadata(&path).ok()?;
        let modified = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        archive.push(SnapshotEntry {
            path: path
                .strip_prefix(&vault.root)
                .unwrap_or(&path)
                .display()
                .to_string(),
            mtime_ns: modified.as_nanos(),
            size: metadata.len(),
        });
    }
    archive.sort_by(|a, b| a.path.cmp(&b.path));

    Some(SourceSnapshot {
        version: SNAPSHOT_VERSION,
        // A vault without a schema file fingerprints as 0: creating one
        // later moves the fingerprint and rebuilds.
        schema_mtime_ns: file_mtime_ns(&vault.schema_path()).unwrap_or(0),
        declared: declared_fingerprint,
        archive,
        dirs,
        registered,
    })
}

/// The aggregate fingerprint of one top-level source directory tree.
///
/// The canonical content-walk exclusion
/// ([`crate::walk::excludes_entry`]) — same rule as [`markdown_files`]:
/// hidden entries and the resolver's storage trees are skipped. A missing
/// directory fingerprints as zeros so creating or removing the whole tree
/// is still detected. File type comes from the readdir entry (no syscall
/// on Linux); mtime and size come from ONE `metadata` per file; directories
/// get one `metadata` each.
fn dir_fingerprint(vault: &Vault, dir: &Path) -> Option<DirFingerprint> {
    let path = dir
        .strip_prefix(&vault.root)
        .unwrap_or(dir)
        .display()
        .to_string();
    // One comparison form per tree and one for the walk root: every entry
    // is compared lexically, so the fingerprint stays one stat per file.
    let storage_roots = crate::storage::StorageRoots::for_vault(vault);
    if !dir.is_dir() {
        return Some(DirFingerprint {
            path,
            file_count: 0,
            sum_size: 0,
            latest_mtime_ns: 0,
            dir_mtime_ns: 0,
        });
    }
    let mut file_count = 0u64;
    let mut sum_size = 0u64;
    let mut latest_mtime_ns = 0u128;
    let mut dir_mtime_ns = 0u128;
    let mut stack = vec![crate::vault::comparison_form(dir)];
    while let Some(current) = stack.pop() {
        if let Ok(metadata) = fs::metadata(&current)
            && let Ok(modified) = metadata.modified()
            && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            dir_mtime_ns = dir_mtime_ns.max(duration.as_nanos());
        }
        let entries = fs::read_dir(&current).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            let file_type = entry.file_type().ok()?;
            if crate::walk::excludes_entry(&storage_roots, &entry) {
                continue;
            }
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "md")
            {
                let metadata = entry.metadata().ok()?;
                file_count += 1;
                sum_size += metadata.len();
                if let Ok(modified) = metadata.modified()
                    && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
                {
                    latest_mtime_ns = latest_mtime_ns.max(duration.as_nanos());
                }
            }
        }
    }
    Some(DirFingerprint {
        path,
        file_count,
        sum_size,
        latest_mtime_ns,
        dir_mtime_ns,
    })
}

/// The mtime of `path` in nanoseconds since the epoch, when it exists.
fn file_mtime_ns(path: &Path) -> Option<u128> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos())
}

/// The number of source entries the recorded snapshot covers: every
/// markdown file, the registered files (one entry each), plus ONE entry per
/// archive log file. Exposed for observability and tests — the
/// archive-as-one-entry contract is asserted against this. `None` when no
/// snapshot is recorded.
#[must_use]
pub fn snapshot_file_count(vault: &Vault) -> Option<usize> {
    read_snapshot(vault).map(|snapshot| {
        let files: u64 = snapshot.dirs.iter().map(|dir| dir.file_count).sum();
        let extras = snapshot.archive.len() + snapshot.registered.len();
        usize::try_from(files + u64::try_from(extras).unwrap_or(u64::MAX)).unwrap_or(usize::MAX)
    })
}

/// Record the source fingerprint captured at the start of the build
/// next to the tantivy index (the START-of-build fingerprint,
/// not the commit-time state — a write landing mid-build must keep the
/// snapshot stale so the next search catches up).
///
/// # Errors
///
/// [`IndexError::Io`] when the snapshot cannot be written.
fn write_snapshot(vault: &Vault, snapshot: Option<SourceSnapshot>) -> Result<(), IndexError> {
    let Some(snapshot) = snapshot else {
        return Ok(());
    };
    let text = serde_yaml::to_string(&snapshot).map_err(IndexError::from)?;
    // The snapshot is a rebuildable cache, but the write still
    // lands atomically so a torn snapshot never misleads the next read.
    crate::edit_batch::write_atomic(vault.index_dir().join(SNAPSHOT_FILE).as_path(), &text)?;
    Ok(())
}

/// Read the recorded source snapshot, if any.
fn read_snapshot(vault: &Vault) -> Option<SourceSnapshot> {
    let text = fs::read_to_string(vault.index_dir().join(SNAPSHOT_FILE)).ok()?;
    serde_yaml::from_str(&text).ok()
}

/// Recursively list the `.md` files under `dir` (absent or empty
/// directories yield an empty list), path-sorted. Delegates to the ONE
/// shared recursive walk (`crate::walk::collect_markdown`), whose
/// canonical exclusion rule skips hidden entries — `docs/.trash/`,
/// `issues/.archive/`, and every other dot-directory — and the resolver's
/// storage trees (`vault` supplies the roots they are qualified against).
/// The archive holds JSONL records, not markdown.
///
/// # Errors
///
/// [`IndexError::Io`] on filesystem errors (the shared walk's error is
/// mapped into the index error type here).
pub fn markdown_files(vault: &Vault, dir: &Path) -> Result<Vec<PathBuf>, IndexError> {
    let mut out = crate::walk::collect_markdown(vault, dir)
        .map_err(|error| IndexError::Io(error.into_io()))?;
    out.sort();
    Ok(out)
}

/// Build the tantivy schema and capture its field handles.
///
/// `title` and `body` use tantivy's built-in `en_stem` tokenizer (simple
/// tokenization, lowercasing, English Porter2 stemming), so a query for
/// `zebra` matches a document containing `zebras`. The tokenizer ships
/// with tantivy's default [`tantivy::tokenizer::TokenizerManager`], which
/// every index opened by this module uses.
///
/// `declared` carries the vault's declared issue enum fields: each gains
/// one u64 ordinal field named `declared_<name>`, holding the value's
/// rank (declaration order, first = highest). The prefix keeps a
/// declared field from colliding with a built-in field name.
#[must_use]
fn build_schema(declared: &BTreeMap<String, EnumField>) -> (Schema, IndexFields) {
    let mut builder = Schema::builder();
    let path = builder.add_text_field("path", STRING | STORED);
    let title = builder.add_text_field(
        "title",
        (TEXT | STORED).set_indexing_options(
            TextFieldIndexing::default()
                .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                .set_tokenizer("en_stem"),
        ),
    );
    let doc_type = builder.add_text_field("doc_type", STRING | STORED);
    let issue_type = builder.add_text_field("issue_type", STRING | STORED);
    let status = builder.add_text_field("status", STRING | STORED);
    let tags = builder.add_text_field("tags", STRING | STORED);
    let body = builder.add_text_field(
        "body",
        TEXT.set_indexing_options(
            TextFieldIndexing::default()
                .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                .set_tokenizer("en_stem"),
        ),
    );
    let archived = builder.add_text_field("archived", STRING | STORED);
    // Schema v5: structure-aware query fields — STRING
    // indexed + STORED (cheap storage, useful for tests).
    // Schema v8: multi-valued — ONE `add_text` per value
    // (a TermQuery then matches any member).
    let headings = builder.add_text_field("headings", STRING | STORED);
    let link_targets = builder.add_text_field("link_targets", STRING | STORED);
    let codeblock_langs = builder.add_text_field("codeblock_langs", STRING | STORED);
    // Schema v5: id and priority fields for exact-match
    // queries. id is a STRING (exact match on the frontmatter id);
    // priority is a STRING (schema v10 — exact match on the named value;
    // the declared ordinal field carries the rank).
    let id = builder.add_text_field("id", STRING | STORED);
    let priority = builder.add_text_field("priority", STRING | STORED);
    // Schema v9: one ordinal field per declared issue enum field.
    let declared_fields: BTreeMap<String, DeclaredField> = declared
        .iter()
        .map(|(name, field)| {
            let ordinal = builder.add_u64_field(
                &declared_field_name(name),
                NumericOptions::default().set_indexed().set_stored(),
            );
            (
                name.clone(),
                DeclaredField {
                    ordinal,
                    values: field.values().to_vec(),
                },
            )
        })
        .collect();
    (
        builder.build(),
        IndexFields {
            path,
            title,
            doc_type,
            issue_type,
            status,
            tags,
            body,
            archived,
            headings,
            link_targets,
            codeblock_langs,
            id,
            priority,
            declared: declared_fields,
        },
    )
}

/// The schema field name of a declared enum field's ordinal.
fn declared_field_name(name: &str) -> String {
    format!("declared_{name}")
}

/// Public constructor for tests that need a schema+fields pair (e.g.
/// creating a temporary index directory for snapshot-bump tests). The
/// schema carries no declared enum fields.
#[doc(hidden)]
#[must_use]
pub fn build_schema_for_test() -> (Schema, IndexFields) {
    build_schema(&BTreeMap::new())
}

/// Public constructor for tests that need a schema+fields pair carrying
/// declared enum fields.
#[doc(hidden)]
#[must_use]
pub fn build_schema_for_test_with(declared: &BTreeMap<String, EnumField>) -> (Schema, IndexFields) {
    build_schema(declared)
}

/// Extract all heading titles from `body`, one entry per heading
/// (multi-valued indexing; space-joined through schema v7).
/// Level-1 headings (the document title) are included so
/// `heading:"My Title"` finds the document by its `# Title`.
fn heading_titles(body: &str) -> Vec<String> {
    use crate::parse;
    parse::flat_headings(body)
        .iter()
        .map(|h| h.title.clone())
        .collect()
}

/// Extract all wikilink targets from `body`, one entry per target
/// (multi-valued indexing; comma-joined through schema v7).
/// Code blocks are stripped before scanning so links inside code
/// samples are not indexed.
fn wikilink_targets(body: &str) -> Vec<String> {
    use crate::parse;
    parse::extract_wikilinks(body)
        .iter()
        .map(|link| link.target.clone())
        .collect()
}

/// Extract the language of every fenced code block from `body`, one
/// entry per block (multi-valued indexing; comma-joined
/// through schema v7). A block without a language is skipped.
fn codeblock_langs(body: &str) -> Vec<String> {
    use crate::codeblock;
    codeblock::codeblocks(body)
        .iter()
        .filter(|block| !block.lang.is_empty())
        .map(|block| block.lang.clone())
        .collect()
}

/// Resolve the field handles from an opened index schema.
fn fields_from(
    schema: &Schema,
    declared: &BTreeMap<String, EnumField>,
) -> Result<IndexFields, TantivyError> {
    let declared_fields = declared
        .iter()
        .map(|(name, field)| {
            Ok((
                name.clone(),
                DeclaredField {
                    ordinal: schema.get_field(&declared_field_name(name))?,
                    values: field.values().to_vec(),
                },
            ))
        })
        .collect::<Result<BTreeMap<_, _>, TantivyError>>()?;
    Ok(IndexFields {
        path: schema.get_field("path")?,
        title: schema.get_field("title")?,
        doc_type: schema.get_field("doc_type")?,
        issue_type: schema.get_field("issue_type")?,
        status: schema.get_field("status")?,
        tags: schema.get_field("tags")?,
        body: schema.get_field("body")?,
        archived: schema.get_field("archived")?,
        headings: schema.get_field("headings")?,
        link_targets: schema.get_field("link_targets")?,
        codeblock_langs: schema.get_field("codeblock_langs")?,
        id: schema.get_field("id")?,
        priority: schema.get_field("priority")?,
        declared: declared_fields,
    })
}

/// Which scan source produced a document, and therefore what its
/// `doc_type` field carries: a docs-tree file's frontmatter `type` (or the
/// constant `doc`), the constant `issue` for an issue file — whose
/// frontmatter `type` is the issue type and rides `issue_type` — or a
/// register entry's declared type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DocumentType<'a> {
    /// A file under the configured docs tree.
    DocsTree,
    /// A file under the configured issues tree.
    IssuesTree,
    /// A `managed_paths:` entry; its declared type is the document type.
    Registered(&'a str),
}

/// Build a tantivy document from a parsed source document.
///
/// `source` controls the `doc_type` derivation: a docs-tree file uses its
/// frontmatter `type` (falling back to `doc`), an issue file always
/// indexes as `issue` — its frontmatter `type` is the issue type, not a
/// doc type, and is stored separately in `issue_type` so `issue query
/// --type` can filter on it — and a registered file takes the register
/// entry's declared type.
fn index_document(
    vault: &Vault,
    path: &Path,
    document: &Document,
    source: DocumentType<'_>,
    fields: &IndexFields,
) -> TantivyDocument {
    let relative = path.strip_prefix(&vault.root).unwrap_or(path);
    let doc_type = match source {
        DocumentType::DocsTree => {
            frontmatter_str(document, "type").unwrap_or_else(|| DOC_TYPE.to_string())
        }
        DocumentType::IssuesTree => ISSUE_TYPE.to_string(),
        DocumentType::Registered(declared_type) => declared_type.to_string(),
    };
    let title = frontmatter_str(document, "title").unwrap_or_else(|| {
        // A manifest-title-optional doc has no
        // frontmatter title — prefer the first body H1 over the file
        // stem (the same fallback order `list_docs`/the graph use), so
        // the indexed title is searchable and consistent across the
        // read-side surfaces. The stem stays the last resort.
        crate::parse::headings(&document.body)
            .into_iter()
            .next()
            .map(|heading| heading.title)
            .or_else(|| {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "untitled".to_string())
    });

    let mut doc = TantivyDocument::default();
    doc.add_text(fields.path, relative.display().to_string());
    doc.add_text(fields.title, title);
    doc.add_text(fields.doc_type, doc_type);
    if matches!(source, DocumentType::IssuesTree)
        && let Some(issue_type) = frontmatter_str(document, "type")
    {
        doc.add_text(fields.issue_type, issue_type);
    }
    // A registered file's register entry is its identity: its status,
    // tags, id, priority and declared enum values come from no frontmatter
    // (a stale block is a loader finding, and the read surfaces report
    // none), so only the docs-tree and issue sources index those fields.
    if !matches!(source, DocumentType::Registered(_)) {
        if let Some(status) = frontmatter_str(document, "status") {
            doc.add_text(fields.status, status);
        }
        for tag in frontmatter_tags(document) {
            doc.add_text(fields.tags, tag);
        }
        if let Some(doc_id) = frontmatter_str(document, "id") {
            doc.add_text(fields.id, doc_id);
        }
        if let Some(priority) = frontmatter_str(document, "priority") {
            doc.add_text(fields.priority, priority);
        }
        // Schema v9: a declared enum field indexes as its rank (declaration
        // order, first = highest). A value outside the declared set is not
        // indexed — the conformance rule reports it, and an unranked value
        // must not match a graded query.
        for (name, declared) in &fields.declared {
            if let Some(value) = frontmatter_str(document, name)
                && let Some(rank) = declared.rank(&value)
            {
                doc.add_u64(declared.ordinal, rank);
            }
        }
    }
    doc.add_text(fields.body, &document.body);
    // Schema v8: structure-aware fields, one term per value
    // (multi-valued — a TermQuery matches any member). The managed
    // `## Comments` span is scoped out of the structural member fields
    // through the shared graph/lint classification: a link inside the span
    // is comment content and its headings — the element headings and any
    // heading lines in comment bodies — are not document structure, while
    // the `## Comments` heading itself stays. `body` and `code` keep the
    // span (comment text and fenced blocks inside comment bodies stay
    // indexed), and a plain file's user `## Comments` stays ordinary (the
    // mask's `None`).
    let text = document.to_markdown();
    let display = crate::lint::display_path(vault, path);
    let docs_root = crate::graph::vault_relative_path(vault, &vault.docs_dir());
    let issues_root = crate::graph::vault_relative_path(vault, &vault.issues_dir());
    let masked =
        crate::graph::mask_managed_comments_span(&display, &text, &docs_root, &issues_root);
    // The mask preserves byte length and the parsed body is the
    // reconstructed text's suffix, so the masked body is its tail of the
    // body's length.
    let body_start = text.len() - document.body.len();
    let link_source = masked
        .as_deref()
        .map_or(document.body.as_str(), |masked_text| {
            &masked_text[body_start..]
        });
    let headings = if masked.is_some() {
        crate::fold::span_scoped_flat_headings(&document.body)
            .into_iter()
            .map(|heading| heading.title)
            .collect()
    } else {
        heading_titles(&document.body)
    };
    for heading in headings {
        doc.add_text(fields.headings, heading);
    }
    for target in wikilink_targets(link_source) {
        doc.add_text(fields.link_targets, target);
    }
    for lang in codeblock_langs(&document.body) {
        doc.add_text(fields.codeblock_langs, lang);
    }
    doc
}

/// The string value of a frontmatter field, if present.
fn frontmatter_str(document: &Document, name: &str) -> Option<String> {
    document
        .frontmatter
        .as_ref()
        .and_then(|fm| fm.get(YamlValue::String(name.to_string())))
        .and_then(YamlValue::as_str)
        .map(str::to_string)
}

/// The individual frontmatter tags of a document: the `tags` key (docs)
/// plus the `labels` key (issues), each a YAML sequence of scalars or a
/// comma-separated string. One entry per tag — the indexer
/// stores each as its own term, so `tags:<x>` matches any single tag on
/// a multi-tag document. Empty when absent or empty.
fn frontmatter_tags(document: &Document) -> Vec<String> {
    let mut tags = Vec::new();
    for key in ["tags", "labels"] {
        let Some(value) = document
            .frontmatter
            .as_ref()
            .and_then(|fm| fm.get(YamlValue::String(key.to_string())))
        else {
            continue;
        };
        match value {
            YamlValue::String(text) => {
                for part in text.split(',') {
                    let part = part.trim();
                    if !part.is_empty() {
                        tags.push(part.to_string());
                    }
                }
            }
            YamlValue::Sequence(items) => {
                for part in items.iter().filter_map(YamlValue::as_str) {
                    let part = part.trim();
                    if !part.is_empty() {
                        tags.push(part.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    tags
}

/// The stored string value of a field (empty when absent).
fn stored(doc: &TantivyDocument, field: Field) -> String {
    stored_opt(doc, field).unwrap_or_default()
}

/// The stored string value of a field, when present.
fn stored_opt(doc: &TantivyDocument, field: Field) -> Option<String> {
    doc.get_first(field)
        .and_then(|value| TantivyValue::as_str(&value))
        .map(str::to_string)
}

#[cfg(test)]
mod index_dir_replace_tests {
    //! Deterministic coverage for the index directory replacement seam: the
    //! injected-operation core proves the rename-first sequence and retry
    //! policy, and the real-filesystem test proves parking, best-effort
    //! cleanup and sweeping on a temporary directory.

    #![expect(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "tests unwrap freely"
    )]

    use super::{IndexError, PARKED_INDEX_PREFIX, ParkedIndexDir, replace_index_dir_with};
    use std::cell::Cell;
    use std::fs;
    use std::io::{Error, ErrorKind};
    use std::path::{Path, PathBuf};

    const CANONICAL: &str = "/vault/.nask/index";
    const PARKED: &str = "/vault/.nask/index-trash-1-0";

    #[test]
    fn rename_success_returns_parked_path_without_removal() {
        let renames = Cell::new(0);
        let removals = Cell::new(0);
        let result = replace_index_dir_with(
            Path::new(CANONICAL),
            Path::new(PARKED),
            |canonical, destination| {
                assert_eq!(canonical, Path::new(CANONICAL));
                assert_eq!(destination, Path::new(PARKED));
                renames.set(renames.get() + 1);
                Ok(())
            },
            |_canonical| {
                removals.set(removals.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(renames.get(), 1);
        assert_eq!(removals.get(), 0);
        assert_eq!(result.as_deref(), Some(Path::new(PARKED)));
    }

    #[test]
    fn rename_failure_removes_once_when_removal_succeeds() {
        let renames = Cell::new(0);
        let removals = Cell::new(0);
        let result = replace_index_dir_with(
            Path::new(CANONICAL),
            Path::new(PARKED),
            |_, _| {
                renames.set(renames.get() + 1);
                Err(Error::other("rename failed"))
            },
            |canonical| {
                assert_eq!(canonical, Path::new(CANONICAL));
                removals.set(removals.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(renames.get(), 1);
        assert_eq!(removals.get(), 1);
        assert!(result.is_none());
    }

    #[test]
    fn rename_failure_retries_directory_not_empty_twice_then_succeeds() {
        let removals = Cell::new(0);
        let result = replace_index_dir_with(
            Path::new(CANONICAL),
            Path::new(PARKED),
            |_, _| Err(Error::other("rename failed")),
            |_| {
                removals.set(removals.get() + 1);
                if removals.get() < 3 {
                    Err(Error::new(ErrorKind::DirectoryNotEmpty, "late entry"))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(removals.get(), 3);
        assert!(result.is_none());
    }

    #[test]
    fn rename_failure_propagates_persistent_directory_not_empty_after_three_attempts() {
        let removals = Cell::new(0);
        let error = replace_index_dir_with(
            Path::new(CANONICAL),
            Path::new(PARKED),
            |_, _| Err(Error::other("rename failed")),
            |_| {
                removals.set(removals.get() + 1);
                Err(Error::new(ErrorKind::DirectoryNotEmpty, "late entry"))
            },
        )
        .unwrap_err();
        assert_eq!(removals.get(), 3);
        assert!(matches!(
            error,
            IndexError::Io(ref io) if io.kind() == ErrorKind::DirectoryNotEmpty
        ));
    }

    #[test]
    fn rename_failure_propagates_other_removal_error_after_one_attempt() {
        let removals = Cell::new(0);
        let error = replace_index_dir_with(
            Path::new(CANONICAL),
            Path::new(PARKED),
            |_, _| Err(Error::other("rename failed")),
            |_| {
                removals.set(removals.get() + 1);
                Err(Error::new(ErrorKind::PermissionDenied, "denied"))
            },
        )
        .unwrap_err();
        assert_eq!(removals.get(), 1);
        assert!(matches!(
            error,
            IndexError::Io(ref io) if io.kind() == ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn rename_failure_treats_not_found_removal_as_success() {
        let removals = Cell::new(0);
        let result = replace_index_dir_with(
            Path::new(CANONICAL),
            Path::new(PARKED),
            |_, _| Err(Error::other("rename failed")),
            |_| {
                removals.set(removals.get() + 1);
                Err(Error::new(ErrorKind::NotFound, "already gone"))
            },
        )
        .unwrap();
        assert_eq!(removals.get(), 1);
        assert!(result.is_none());
    }

    fn parked_siblings(parent: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(parent)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(PARKED_INDEX_PREFIX))
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn build_tolerates_late_entry_in_parked_predecessor() {
        let root =
            crate::test_support::scratch_path(format!("nask-index-parked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let index_dir = root.join("index");

        // Cold path: an absent canonical directory is neither renamed nor removed.
        let cold = ParkedIndexDir::replace(&index_dir).unwrap();
        assert!(cold.0.is_none());
        assert_eq!(parked_siblings(&root), Vec::<PathBuf>::new());

        // Warm path: the canonical directory is renamed to a unique sibling.
        fs::create_dir_all(&index_dir).unwrap();
        fs::write(index_dir.join("segment.dat"), b"old index bytes").unwrap();
        let replacement = ParkedIndexDir::replace(&index_dir).unwrap();
        let parked = replacement
            .0
            .clone()
            .expect("the warm path parks the directory");
        assert!(
            !index_dir.exists(),
            "the canonical directory was renamed away"
        );
        assert_eq!(parked.parent(), Some(root.as_path()));
        assert!(
            parked
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(PARKED_INDEX_PREFIX)),
            "the parked sibling carries the shared prefix: {}",
            parked.display()
        );
        assert_eq!(
            fs::read(parked.join("segment.dat")).unwrap(),
            b"old index bytes"
        );

        // A late entry in the parked tree is tolerated by best-effort cleanup.
        fs::write(parked.join("late-entry.tmp"), b"late").unwrap();
        replacement.discard();
        assert!(
            !parked.exists(),
            "cleanup removes the parked tree with its late entry"
        );

        // A parked tree left behind by a failed cleanup or crash is reclaimed
        // by the next replacement's sweep.
        let stale_parked = root.join(format!("{PARKED_INDEX_PREFIX}stale"));
        fs::create_dir_all(&stale_parked).unwrap();
        fs::write(stale_parked.join("late-entry.tmp"), b"late").unwrap();
        fs::create_dir_all(&index_dir).unwrap();
        fs::write(index_dir.join("segment.dat"), b"newer index bytes").unwrap();
        let following = ParkedIndexDir::replace(&index_dir).unwrap();
        let following_parked = following.0.clone().expect("the second warm build parks");
        assert!(
            !stale_parked.exists(),
            "the next sweep reclaims the stale parked tree"
        );
        following.discard();
        assert_eq!(parked_siblings(&root), Vec::<PathBuf>::new());
        assert!(!following_parked.exists());
        assert!(!index_dir.exists());

        // Cleanup errors are swallowed rather than surfaced.
        let not_a_directory = root.join("not-a-directory");
        fs::write(&not_a_directory, b"file").unwrap();
        ParkedIndexDir(Some(not_a_directory.clone())).discard();
        assert!(
            not_a_directory.is_file(),
            "cleanup error leaves the entry untouched"
        );
    }
}
