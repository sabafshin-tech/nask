// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Derived full-text index tests.
//!
//! Contract under test:
//! - `Index::open` returns `None` before the index is built.
//! - `build` indexes every doc (`docs/**/*.md`) and issue
//!   (`issues/**/*.md`), deriving `doc_type` from frontmatter `type` or
//!   the containing directory, and is idempotent.
//! - `search` ranks by full-text relevance over title + body and applies
//!   `doc_type` / `status` term filters and a result cap.
//! - `needs_rebuild` is `true` until a successful build.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![allow(deprecated)] // tests keep calling the deprecated search()/search_scoped() API

use std::fs;
use std::path::{Path, PathBuf};

use nask_core::doc;
use nask_core::index::{self, Index, IndexError, SearchHit};
use nask_core::vault::{PathsConfig, Vault};
use tantivy::TantivyDocument;
use tantivy::collector::TopDocs;

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-index-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    Vault::init(&dir, "NASK").unwrap()
}

fn hit_paths(hits: &[SearchHit]) -> Vec<String> {
    hits.iter()
        .map(|hit| hit.path.display().to_string())
        .collect()
}

/// Write a raw markdown file with the given frontmatter (without
/// delimiters) and body.
fn write_markdown(path: &Path, frontmatter: &str, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("---\n{frontmatter}---\n{body}")).unwrap();
}

#[test]
fn open_before_build_returns_none() {
    let vault = init_vault("open-none");
    assert!(index::needs_rebuild(&vault));
    assert!(Index::open(&vault).unwrap().is_none());
}

#[test]
fn build_then_needs_rebuild_false_and_open_some() {
    let vault = init_vault("build-open");
    doc::create_doc(&vault, "doc", "Hello Search", Some("seed body")).unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));
    assert!(Index::open(&vault).unwrap().is_some());
}

#[test]
fn search_finds_by_title() {
    let vault = init_vault("title");
    doc::create_doc(&vault, "adr", "Searchable ADR", Some("zebra migrations")).unwrap();
    doc::create_doc(&vault, "doc", "Unrelated", Some("nothing here")).unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let hits = index.search("searchable", None, None, 20).unwrap();
    let paths = hit_paths(&hits);
    assert!(
        paths.contains(&"docs/adr/ADR-0001-searchable-adr.md".to_string()),
        "expected docs/adr/ADR-0001-searchable-adr.md in {paths:?}"
    );
    assert!(
        !paths.contains(&"docs/unrelated.md".to_string()),
        "did not expect docs/unrelated.md in {paths:?}"
    );
}

#[test]
fn search_finds_by_body() {
    let vault = init_vault("body");
    doc::create_doc(&vault, "adr", "Searchable ADR", Some("zebra migrations")).unwrap();
    doc::create_doc(&vault, "doc", "Unrelated", Some("nothing here")).unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let hits = index.search("zebra", None, None, 20).unwrap();
    let paths = hit_paths(&hits);
    assert!(
        paths.contains(&"docs/adr/ADR-0001-searchable-adr.md".to_string()),
        "expected docs/adr/ADR-0001-searchable-adr.md in {paths:?}"
    );
}

#[test]
fn search_filters_by_doc_type() {
    let vault = init_vault("type-filter");
    doc::create_doc(&vault, "adr", "Adr One", Some("banana transport")).unwrap();
    doc::create_doc(&vault, "doc", "Doc One", Some("banana transport")).unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let hits = index.search("banana", Some("adr"), None, 20).unwrap();
    let paths = hit_paths(&hits);
    assert_eq!(
        paths,
        vec!["docs/adr/ADR-0001-adr-one.md".to_string()],
        "{paths:?}"
    );
}

#[test]
fn search_filters_by_status() {
    let vault = init_vault("status-filter");
    doc::create_doc(&vault, "adr", "Adr One", Some("banana transport")).unwrap();
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Issue One\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n  - bug\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana leak in the core\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let draft = hit_paths(&index.search("banana", None, Some("draft"), 20).unwrap());
    assert_eq!(
        draft,
        vec!["docs/adr/ADR-0001-adr-one.md".to_string()],
        "{draft:?}"
    );

    let open = hit_paths(&index.search("banana", None, Some("open"), 20).unwrap());
    assert_eq!(open, vec!["issues/issue-1.md".to_string()], "{open:?}");
}

#[test]
fn search_caps_results_at_limit() {
    let vault = init_vault("limit");
    for i in 0..5 {
        doc::create_doc(&vault, "doc", &format!("Doc {i}"), Some("common phrase")).unwrap();
    }
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    assert_eq!(index.search("common", None, None, 3).unwrap().len(), 3);
    assert_eq!(index.search("common", None, None, 20).unwrap().len(), 5);
}

#[test]
fn rebuild_is_idempotent() {
    let vault = init_vault("rebuild");
    doc::create_doc(&vault, "adr", "Adr One", Some("banana transport")).unwrap();
    doc::create_doc(&vault, "doc", "Doc One", Some("banana transport")).unwrap();
    index::build(&vault).unwrap();

    let first = hit_paths(
        &Index::open(&vault)
            .unwrap()
            .unwrap()
            .search("banana", None, None, 20)
            .unwrap(),
    );
    index::build(&vault).unwrap();
    let second = hit_paths(
        &Index::open(&vault)
            .unwrap()
            .unwrap()
            .search("banana", None, None, 20)
            .unwrap(),
    );

    let mut sorted_first = first;
    sorted_first.sort();
    let mut sorted_second = second;
    sorted_second.sort();
    assert_eq!(sorted_first, sorted_second);
    assert_eq!(sorted_first.len(), 2);
}

#[test]
fn build_indexes_issues_with_inferred_type() {
    let vault = init_vault("issues");
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Issue One\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n  - bug\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana leak in the core\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let hits = index.search("banana", None, None, 20).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].doc_type, "issue");
    assert_eq!(hits[0].status.as_deref(), Some("open"));
}

#[test]
fn issue_frontmatter_type_does_not_leak_into_doc_type_filter() {
    // Issue files carry an *issue type* in frontmatter `type` (task, bug,
    // ...); they must still index as doc_type `issue` so
    // `--type issue` queries find them.
    let vault = init_vault("issue-type-index");
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Bug Issue\ntype: bug\nstatus: open\npriority: PriorityUnassigned\nlabels:\n  - bug\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana leak in the core\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let hits = index.search("banana", Some("issue"), None, 20).unwrap();
    assert_eq!(
        hit_paths(&hits),
        vec!["issues/issue-1.md".to_string()],
        "issue files must be findable as doc_type issue"
    );
    assert_eq!(hits[0].doc_type, "issue");
    let bogus = index.search("banana", Some("bug"), None, 20).unwrap();
    assert!(bogus.is_empty(), "issue type must not index as doc_type");
}

#[test]
fn hits_carry_title_type_status_and_score() {
    let vault = init_vault("hit-fields");
    doc::create_doc(&vault, "adr", "Ranked ADR", Some("quux deep dive")).unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let hits = index.search("quux", None, None, 20).unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.title, "Ranked ADR");
    assert_eq!(hit.doc_type, "adr");
    assert_eq!(hit.status.as_deref(), Some("draft"));
    assert!(hit.score > 0.0);
    assert_eq!(hit.path, PathBuf::from("docs/adr/ADR-0001-ranked-adr.md"));
}

#[test]
fn build_skips_unparseable_documents_and_indexes_the_rest() {
    let vault = init_vault("broken-skip");
    doc::create_doc(&vault, "doc", "Good Doc", Some("zebra migrations")).unwrap();
    // Frontmatter opens but never closes.
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir().join("broken.md"), "---\ntitle: Broken\n").unwrap();

    let report = index::build(&vault).unwrap();
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].0, vault.docs_dir().join("broken.md"));
    assert!(
        report.skipped[0].1.contains("delimiter"),
        "reason should describe the parse failure: {}",
        report.skipped[0].1
    );

    // The remaining documents are searchable.
    let index = Index::open(&vault).unwrap().unwrap();
    let hits = index.search("zebra", None, None, 20).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Good Doc");
}

#[test]
fn build_fails_on_missing_vault() {
    let root =
        nask_core::test_support::scratch_path(format!("nask-no-vault-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault {
        root,
        prefix: "NASK".to_string(),
        paths: PathsConfig::default(),
    };
    match index::build(&vault) {
        Err(IndexError::VaultUnavailable) => {}
        other => panic!("expected IndexError::VaultUnavailable, got {other:?}"),
    }
}

#[test]
fn rebuild_if_needed_rebuilds_when_new_doc_appears() {
    let vault = init_vault("stale-new");
    doc::create_doc(&vault, "doc", "Alpha Doc", Some("first seed")).unwrap();
    index::build(&vault).unwrap();

    // A new doc appears after the index was built.
    doc::create_doc(&vault, "doc", "Beta Doc", Some("second seed")).unwrap();
    index::rebuild_if_needed(&vault).unwrap();

    let index = Index::open(&vault).unwrap().unwrap();
    let hits = index.search("second", None, None, 20).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Beta Doc");
}

#[test]
fn rebuild_if_needed_rebuilds_when_doc_is_trashed() {
    let vault = init_vault("stale-trash");
    let doc = doc::create_doc(&vault, "doc", "Doomed Doc", Some("doomed seed")).unwrap();
    index::build(&vault).unwrap();

    doc::delete_doc(&vault, &doc.field_str("id").unwrap()).unwrap();
    index::rebuild_if_needed(&vault).unwrap();

    let index = Index::open(&vault).unwrap().unwrap();
    let hits = index.search("doomed", None, None, 20).unwrap();
    assert!(
        hits.is_empty(),
        "trashed doc must leave the index: {hits:?}"
    );
}

#[test]
fn needs_rebuild_is_true_after_index_becomes_stale() {
    let vault = init_vault("stale-flag");
    doc::create_doc(&vault, "doc", "Alpha Doc", Some("first")).unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    doc::create_doc(&vault, "doc", "Beta Doc", Some("second")).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "new doc must mark the index stale"
    );
}

#[test]
fn search_rejects_zero_limit() {
    let vault = init_vault("zero-limit");
    doc::create_doc(&vault, "doc", "Zero", Some("seed")).unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    match index.search("seed", None, None, 0) {
        Err(IndexError::InvalidLimit) => {}
        other => panic!("expected InvalidLimit, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// English stemming
// ---------------------------------------------------------------------------

#[test]
fn search_stems_english_plurals() {
    let vault = init_vault("stemming");
    // The title shares NO token with the query — only the stemmed body
    // token 'zebras' (stem 'zebra') can produce the match.
    doc::create_doc(
        &vault,
        "doc",
        "Savanna Watchers",
        Some("zebras cross the savanna"),
    )
    .unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    // Query 'zebra' must match a body containing 'zebras' — the index
    // tokenizes title/body with the English stemmer, so singular and
    // plural forms share a stem.
    let hits = index.search("zebra", None, None, 20).unwrap();
    let paths = hit_paths(&hits);
    assert!(
        paths.contains(&"docs/knowledge/savanna-watchers.md".to_string()),
        "stemmed match expected in {paths:?}"
    );

    // The reverse direction works too: a plural query matches a singular
    // stem in the document.
    let plural_query = index.search("zebras", None, None, 20).unwrap();
    assert!(
        hit_paths(&plural_query).contains(&"docs/knowledge/savanna-watchers.md".to_string()),
        "plural query must match: {plural_query:?}"
    );
}

#[test]
fn search_empty_query_matches_all_with_filters() {
    let vault = init_vault("empty-query");
    doc::create_doc(&vault, "adr", "Adr One", Some("banana transport")).unwrap();
    doc::create_doc(&vault, "doc", "Doc One", Some("banana transport")).unwrap();
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let all = index.search("", None, None, 20).unwrap();
    assert_eq!(all.len(), 2);

    let adr_only = index.search("", Some("adr"), None, 20).unwrap();
    assert_eq!(
        hit_paths(&adr_only),
        vec!["docs/adr/ADR-0001-adr-one.md".to_string()]
    );
}

// ---------------------------------------------------------------------------
// Archive integration: closed issues stay searchable via the JSONL
// archive; the archive log is one snapshot entry (mtime+size), not a
// per-line stat-walk.
// ---------------------------------------------------------------------------

/// Create an issue and close it through the canonical core flow
/// (close + `write_issue` compacts to the archive).
fn create_and_close(vault: &Vault, title: &str, body: &str) -> String {
    let mut issue = nask_core::issue::create_issue(vault, title, Some(body)).unwrap();
    issue
        .close("done", "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(vault, &issue).unwrap();
    issue.id
}

#[test]
fn build_indexes_archived_closed_issues() {
    let vault = init_vault("index-archived");
    let id = create_and_close(&vault, "Zebra migration", "zebra stripes everywhere");
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    // Full-text hit on the archived record, marked as archived, with the
    // archive path carrying the id marker.
    let hits = index.search("zebra", None, None, 20).unwrap();
    assert_eq!(
        hits.len(),
        1,
        "the archived closed issue must be searchable"
    );
    assert!(
        hits[0]
            .path
            .display()
            .to_string()
            .contains(&format!("closed.jsonl#{id}")),
        "hit path must point at the archive record: {}",
        hits[0].path.display()
    );
    assert!(hits[0].archived, "archive hits carry the archived marker");
    assert_eq!(hits[0].doc_type, "issue");
    assert_eq!(hits[0].status.as_deref(), Some("closed"));

    // Status filter finds it (status is stored on the record).
    let closed_only = index.search("", Some("issue"), Some("closed"), 20).unwrap();
    assert_eq!(closed_only.len(), 1);
    let open_only = index.search("", Some("issue"), Some("open"), 20).unwrap();
    assert_eq!(open_only, [] as [nask_core::index::SearchHit; 0]);
}

#[test]
fn reopened_issue_suppresses_stale_archived_record() {
    // A reopened issue has a live markdown file AND its stale archived
    // record in closed.jsonl. The live file wins: the index must not
    // contain the archived duplicate, and status queries must reflect
    // the live status only.
    let vault = init_vault("index-reopened");
    let mut issue = nask_core::issue::create_issue(&vault, "Reopened zebra", Some("zebra body"))
        .expect("create");
    issue
        .close("done", "2026-08-04T10:00:00Z", false)
        .expect("close");
    nask_core::issue::write_issue(&vault, &issue).expect("compact");
    let mut reopened = nask_core::issue::read_issue(&vault, &issue.id).expect("read archived");
    reopened.reopen("2026-08-05T10:00:00Z").expect("reopen");
    nask_core::issue::write_issue(&vault, &reopened).expect("materialize");

    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    // Full-text hit: exactly ONE result — the live file, not archived.
    let hits = index.search("zebra", None, None, 20).unwrap();
    assert_eq!(
        hits.len(),
        1,
        "reopened issue must appear exactly once: {hits:?}"
    );
    assert!(!hits[0].archived, "live hit only: {hits:?}");
    assert_eq!(hits[0].status.as_deref(), Some("open"), "{hits:?}");
    assert!(
        !hits[0].path.display().to_string().contains("closed.jsonl"),
        "archived duplicate must be excluded: {hits:?}"
    );

    // status:closed must NOT match the reopened issue (live status
    // only); status:open finds it.
    let closed_only = index.search("", Some("issue"), Some("closed"), 20).unwrap();
    assert!(
        closed_only.is_empty(),
        "reopened issue must not match status:closed: {closed_only:?}"
    );
    let open_only = index.search("", Some("issue"), Some("open"), 20).unwrap();
    assert_eq!(open_only.len(), 1, "{open_only:?}");

    // id: query returns the live record only.
    let expr = nask_core::query::parse_query(&format!("id:{}", issue.id)).expect("parse");
    let compiled = nask_core::query::compile_query(&expr, &index.tantivy_index, &index.fields)
        .expect("compile");
    let searcher = index.tantivy_index.reader().unwrap().searcher();
    let top = searcher
        .search(&compiled, &TopDocs::with_limit(20).order_by_score())
        .expect("search");
    let mut id_hits: Vec<SearchHit> = Vec::new();
    for (score, doc_address) in top {
        let doc: TantivyDocument = searcher.doc(doc_address).expect("doc");
        id_hits.push(SearchHit {
            path: PathBuf::from(
                doc.get_first(index.fields.path)
                    .and_then(|v| tantivy::schema::Value::as_str(&v))
                    .unwrap_or_default(),
            ),
            title: doc
                .get_first(index.fields.title)
                .and_then(|v| tantivy::schema::Value::as_str(&v))
                .unwrap_or_default()
                .to_string(),
            doc_type: String::new(),
            status: None,
            archived: false,
            score,
        });
    }
    assert_eq!(
        id_hits.len(),
        1,
        "id: query must return live only: {id_hits:?}"
    );
    assert!(
        !id_hits[0]
            .path
            .display()
            .to_string()
            .contains("closed.jsonl"),
        "{id_hits:?}"
    );
}

#[test]
fn rebuild_picks_up_new_archive_appends() {
    let vault = init_vault("index-rebuild-archived");
    let first = create_and_close(&vault, "First zebra", "first zebra body");
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // A later close appends to the same log file: one entry changed, so
    // staleness is detected and the rebuild includes the new record.
    let second = create_and_close(&vault, "Second zebra", "second zebra body");
    assert!(
        index::needs_rebuild(&vault),
        "archive append must stale the index"
    );
    let report = index::rebuild_if_needed(&vault).unwrap();
    assert_eq!(
        report.skipped,
        [] as [(std::path::PathBuf, std::string::String); 0]
    );

    let index = Index::open(&vault).unwrap().unwrap();
    let hits = index.search("zebra", None, None, 20).unwrap();
    let paths: Vec<String> = hit_paths(&hits);
    assert!(
        paths
            .iter()
            .any(|p| p.contains(&format!("closed.jsonl#{first}"))),
        "first archived issue still searchable: {paths:?}"
    );
    assert!(
        paths
            .iter()
            .any(|p| p.contains(&format!("closed.jsonl#{second}"))),
        "newly archived issue searchable after rebuild: {paths:?}"
    );
    assert!(!index::needs_rebuild(&vault));
}

#[test]
fn archive_log_is_a_single_snapshot_entry() {
    let vault = init_vault("snapshot-archive-one");
    // Three closes = three lines in ONE log file.
    for i in 0..3 {
        create_and_close(&vault, &format!("Closed {i}"), &format!("body {i}"));
    }
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    let md_count = index::markdown_files(&vault, &vault.issues_dir())
        .unwrap()
        .len();
    let entries = index::snapshot_file_count(&vault).expect("snapshot recorded");
    assert_eq!(
        entries,
        md_count + 1,
        "the whole archive log is one snapshot entry (closed.jsonl); trash does not exist yet"
    );

    // Another close changes the log's mtime+size — still ONE entry.
    create_and_close(&vault, "Closed 3", "body 3");
    assert!(index::needs_rebuild(&vault));
    index::build(&vault).unwrap();
    let entries = index::snapshot_file_count(&vault).expect("snapshot recorded");
    assert_eq!(
        entries,
        md_count + 1,
        "appends must not grow the snapshot: one entry per log file"
    );
    assert!(!index::needs_rebuild(&vault));
}

// ---------------------------------------------------------------------------
// Aggregate staleness fingerprint: the snapshot is a per-top-level-dir
// (count, size-sum, latest-mtime) fingerprint plus archive entries and
// the schema mtime, so a warm query short-circuits without a per-file
// stat walk or a 100k-entry snapshot parse. Every staleness trigger
// still rebuilds.
// ---------------------------------------------------------------------------

/// The snapshot file recording the sources the index was built from.
fn snapshot_path(vault: &Vault) -> PathBuf {
    vault.index_dir().join("snapshot.json")
}

#[test]
fn fingerprint_match_does_not_rewrite_snapshot() {
    let vault = init_vault("fp-match");
    doc::create_doc(&vault, "doc", "Alpha Doc", Some("alpha seed")).unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // Repeated warm checks must short-circuit: the fingerprint matches, so
    // no rebuild happens and the recorded snapshot is untouched.
    let before = fs::read(snapshot_path(&vault)).unwrap();
    for _ in 0..3 {
        assert!(!index::needs_rebuild(&vault));
    }
    let after = fs::read(snapshot_path(&vault)).unwrap();
    assert_eq!(
        before, after,
        "a fingerprint match must not rebuild (snapshot untouched)"
    );
}

#[test]
fn snapshot_is_an_aggregate_fingerprint() {
    let vault = init_vault("fp-shape");
    doc::create_doc(&vault, "doc", "Alpha Doc", Some("alpha seed")).unwrap();
    index::build(&vault).unwrap();

    /* The snapshot is an aggregate fingerprint: per-directory aggregate
    entries (count, size-sum, latest mtime), the declared enum fields,
    and the schema mtime — not a per-file list. */
    let text = fs::read_to_string(snapshot_path(&vault)).unwrap();
    assert!(
        text.contains("version: 11"),
        "snapshot version must be 11:\n{text}"
    );
    assert!(
        text.contains("registered:"),
        "snapshot must record the register's per-file entries:\n{text}"
    );
    assert!(
        text.contains("declared:"),
        "snapshot must record the declared enum fields:\n{text}"
    );
    assert!(
        text.contains("dirs:"),
        "snapshot must record per-dir aggregates:\n{text}"
    );
    assert!(
        text.contains("file_count:"),
        "snapshot must record file counts:\n{text}"
    );
    assert!(
        text.contains("latest_mtime_ns:"),
        "snapshot must record the latest file mtime:\n{text}"
    );
    assert!(
        text.contains("schema_mtime_ns:"),
        "snapshot must record the schema mtime:\n{text}"
    );
}

#[test]
fn fingerprint_detects_in_place_content_edit() {
    let vault = init_vault("fp-edit");
    let doc = doc::create_doc(&vault, "doc", "Alpha Doc", Some("alpha seed")).unwrap();
    let path = doc.path;
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // Same path, same byte count — only the mtime moves. The latest-file-
    // mtime aggregate must still catch it (directory mtimes do not move on
    // an in-place write).
    let original = fs::read(&path).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    fs::write(&path, original).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "an in-place content edit (mtime bump) must stale the index"
    );
}

#[test]
fn fingerprint_detects_deleted_file() {
    let vault = init_vault("fp-delete");
    let doc = doc::create_doc(&vault, "doc", "Doomed Doc", Some("doomed seed")).unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    fs::remove_file(&doc.path).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a deleted file must stale the index"
    );
}

#[test]
fn fingerprint_detects_nested_new_file() {
    let vault = init_vault("fp-nested");
    doc::create_doc(&vault, "doc", "Alpha Doc", Some("alpha seed")).unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // A new file one level deep — the tree walk must see it.
    write_markdown(
        &vault.docs_dir().join("sub/beta.md"),
        "title: Beta\n",
        "beta body",
    );
    assert!(
        index::needs_rebuild(&vault),
        "a nested new file must stale the index"
    );
}

#[test]
fn fingerprint_detects_schema_change() {
    let vault = init_vault("fp-schema");
    doc::create_doc(&vault, "doc", "Alpha Doc", Some("alpha seed")).unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // Write schema.yaml to disk (schema stays built-in-only by default;
    // creating it manually is the user-override path). Same content,
    // new mtime: the schema fingerprint must move.
    let schema = vault.schema_path();
    fs::write(&schema, nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    fs::write(&schema, nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a schema change must stale the index"
    );
}

// ---------------------------------------------------------------------------
// scoped search: Docs / Issues scopes + issue-type filter
// ---------------------------------------------------------------------------

fn seed_doc_and_issue(vault: &Vault) {
    doc::create_doc(vault, "doc", "Doc One", Some("banana transport")).unwrap();
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Issue One\ntype: task\nstatus: open\npriority: PriorityUnassigned\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana transport\n",
    );
}

#[test]
fn search_scope_docs_excludes_issues() {
    let vault = init_vault("scope-docs");
    seed_doc_and_issue(&vault);
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    // Plain `search` keeps the whole-vault contract (docs + issues).
    let all = hit_paths(&index.search("banana", None, None, 20).unwrap());
    assert_eq!(all.len(), 2, "whole-vault search sees doc + issue: {all:?}");

    let docs = hit_paths(
        &index
            .search_scoped("banana", index::SearchScope::Docs, None, None, None, 20)
            .unwrap(),
    );
    assert_eq!(
        docs,
        vec!["docs/knowledge/doc-one.md".to_string()],
        "{docs:?}"
    );
}

#[test]
fn search_scope_issues_excludes_docs() {
    let vault = init_vault("scope-issues");
    seed_doc_and_issue(&vault);
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let issues = hit_paths(
        &index
            .search_scoped("banana", index::SearchScope::Issues, None, None, None, 20)
            .unwrap(),
    );
    assert_eq!(issues, vec!["issues/issue-1.md".to_string()], "{issues:?}");
}

#[test]
fn search_scope_issues_filters_by_issue_type() {
    let vault = init_vault("scope-issue-type");
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Bug One\ntype: bug\nstatus: open\npriority: PriorityUnassigned\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana transport\n",
    );
    write_markdown(
        &vault.issues_dir().join("issue-2.md"),
        "id: NASK-bbbb\ntitle: Task One\ntype: task\nstatus: open\npriority: PriorityUnassigned\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana transport\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let bugs = hit_paths(
        &index
            .search_scoped(
                "banana",
                index::SearchScope::Issues,
                None,
                Some("bug"),
                None,
                20,
            )
            .unwrap(),
    );
    assert_eq!(bugs, vec!["issues/issue-1.md".to_string()], "{bugs:?}");

    // The same filter must not bleed into the whole-vault search.
    let whole = hit_paths(&index.search("banana", None, None, 20).unwrap());
    assert_eq!(whole.len(), 2, "{whole:?}");
}

// ---------------------------------------------------------------------------
// Structure fields: headings, link_targets, codeblock_langs
// ---------------------------------------------------------------------------

#[test]
fn schema_v5_snapshot_bump_rebuilds_old_index() {
    let vault = init_vault("schema-v5-rebuild");

    // Write a fake v4 snapshot (version = 4) so the next open detects
    // the mismatch and rebuilds.
    let snapshot_file = vault.index_dir().join("snapshot.json");
    fs::create_dir_all(vault.index_dir()).unwrap();
    // Create a minimal tantivy index directory so open() doesn't return
    // None (we just need the meta.json to exist).
    let (schema, _fields) = nask_core::index::build_schema_for_test();
    let tantivy_index = tantivy::Index::create_in_dir(vault.index_dir(), schema).unwrap();
    // Drop the writer so meta.json is flushed.
    drop(tantivy_index);

    // Write a fake v4 snapshot.
    fs::write(
        &snapshot_file,
        "version: 4\nschema_mtime_ns: 0\narchive: []\ndirs: []\n",
    )
    .unwrap();
    // The existing index should now be detected as v4 (stale) →
    // needs_rebuild should return true.
    assert!(
        index::needs_rebuild(&vault),
        "v4 snapshot must trigger rebuild on schema v5"
    );
}

#[test]
fn schema_structure_fields_populated_per_value() {
    let vault = init_vault("schema-v5-populate");
    // A doc with two headings, a wikilink, and a code block.
    write_markdown(
        &vault.docs_dir().join("structured.md"),
        "id: NASK-zzzz\ntitle: Structured Doc\ntype: doc\n",
        "# Architecture\n\nDecision record with a [[NASK-aaaa|linked issue]] reference.\n\n## Context\n\nSome context.\n\n```rust\nfn main() {}\n```\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    let reader = index.tantivy_index.reader().unwrap();
    let searcher = reader.searcher();
    let docs = searcher
        .search(
            &tantivy::query::AllQuery,
            &tantivy::collector::TopDocs::with_limit(1).order_by_score(),
        )
        .unwrap();
    assert_eq!(docs.len(), 1);
    let doc: TantivyDocument = searcher.doc(docs[0].1).unwrap();

    // headings: one term per heading. Document order is preserved.
    let headings: Vec<String> = doc
        .get_all(index.fields.headings)
        .filter_map(|v| tantivy::schema::Value::as_str(&v).map(str::to_string))
        .collect();
    assert_eq!(
        headings,
        vec!["Architecture".to_string(), "Context".to_string()],
        "headings field must hold one term per heading: {headings:?}"
    );

    // link_targets: one term per wikilink target.
    let link_targets: Vec<String> = doc
        .get_all(index.fields.link_targets)
        .filter_map(|v| tantivy::schema::Value::as_str(&v).map(str::to_string))
        .collect();
    assert_eq!(
        link_targets,
        vec!["NASK-aaaa".to_string()],
        "link_targets field must hold one term per target: {link_targets:?}"
    );

    // codeblock_langs: one term per fenced block language.
    let codeblock_langs: Vec<String> = doc
        .get_all(index.fields.codeblock_langs)
        .filter_map(|v| tantivy::schema::Value::as_str(&v).map(str::to_string))
        .collect();
    assert_eq!(
        codeblock_langs,
        vec!["rust".to_string()],
        "codeblock_langs field must hold one term per language: {codeblock_langs:?}"
    );
}

// ---------------------------------------------------------------------------
// tags:/labels: DSL queries — the `tags` index field is multi-valued
// (one term per tag), fed from docs' `tags` AND issues' `labels`
// frontmatter, plus archived records' labels.
// ---------------------------------------------------------------------------

/// Run a DSL query against a built vault index; returns sorted hit paths.
fn dsl_search(vault: &Vault, query_text: &str) -> Vec<String> {
    let index = Index::open(vault).unwrap().unwrap();
    let expr = nask_core::query::parse_query(query_text).unwrap();
    let compiled =
        nask_core::query::compile_query(&expr, &index.tantivy_index, &index.fields).unwrap();
    let reader = index.tantivy_index.reader().unwrap();
    let searcher = reader.searcher();
    let top = searcher
        .search(
            &*compiled,
            &tantivy::collector::TopDocs::with_limit(20).order_by_score(),
        )
        .unwrap();
    let mut paths: Vec<String> = top
        .iter()
        .map(|(_, addr)| {
            let doc: TantivyDocument = searcher.doc(*addr).unwrap();
            doc.get_first(index.fields.path)
                .and_then(|value| tantivy::schema::Value::as_str(&value))
                .map_or_default(str::to_string)
        })
        .collect();
    paths.sort();
    paths
}

#[test]
fn search_tags_matches_single_label_issue() {
    // Issue files store labels under `labels`; the indexer must also
    // read them into the `tags` field so a live issue with one label is
    // reachable by `tags:urgent` / `labels:urgent`.
    let vault = init_vault("tags-label-issue");
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Labeled Issue\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n  - urgent\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana transport\n",
    );
    index::build(&vault).unwrap();

    let hits = dsl_search(&vault, "labels:urgent");
    assert_eq!(hits, vec!["issues/issue-1.md"], "labels: {hits:?}");
    // tags: is an alias of labels: over the same field.
    let hits = dsl_search(&vault, "tags:urgent");
    assert_eq!(hits, vec!["issues/issue-1.md"], "tags: {hits:?}");
}

#[test]
fn search_tags_matches_multi_tag_doc() {
    // `tags: [a, b]` must index as one term per tag — a comma-joined
    // string term would match no per-tag exact query on 2+ tag docs
    // (the research-note template ships two tags by default).
    let vault = init_vault("tags-multi-doc");
    write_markdown(
        &vault.docs_dir().join("research-note.md"),
        "id: NASK-dddd\ntitle: Multi Tag Note\ntype: research-note\ntags:\n  - research-note\n  - tag-1\n",
        "# Multi Tag Note\n\nBody.\n",
    );
    index::build(&vault).unwrap();

    assert_eq!(
        dsl_search(&vault, "tags:research-note"),
        vec!["docs/research-note.md"],
        "first tag must match"
    );
    assert_eq!(
        dsl_search(&vault, "tags:tag-1"),
        vec!["docs/research-note.md"],
        "second tag must match"
    );
}

#[test]
fn search_labels_alias_works_on_issues_and_archive() {
    // `labels:` (alias of `tags:`) must match live issues
    // from their `labels` frontmatter, and archived records must stay
    // label-searchable — per label, even with multiple labels.
    let vault = init_vault("labels-alias");
    // Live issue with two labels.
    write_markdown(
        &vault.issues_dir().join("issue-1.md"),
        "id: NASK-aaaa\ntitle: Multi Label\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n  - urgent\n  - core\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-02T00:00:00Z\n",
        "banana transport\n",
    );
    // Archived closed issue with two labels (the close flow persists
    // labels into the JSONL record).
    let mut issue =
        nask_core::issue::create_issue(&vault, "Archived Labeled", Some("archived body")).unwrap();
    issue.labels = vec!["urgent".to_string(), "legacy".to_string()];
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    index::build(&vault).unwrap();

    // Live issue: each label matches individually.
    assert_eq!(
        dsl_search(&vault, "labels:core"),
        vec!["issues/issue-1.md"],
        "second live label must match"
    );
    // Archived record: still matched by its labels, per label.
    let hits = dsl_search(&vault, "labels:legacy");
    assert_eq!(hits.len(), 1, "archived record by label: {hits:?}");
    assert!(
        hits[0].contains("closed.jsonl#"),
        "the hit must be the archived record: {hits:?}"
    );
    // Shared label: both live and archived match.
    let hits = dsl_search(&vault, "labels:urgent");
    assert_eq!(hits.len(), 2, "shared label: {hits:?}");
    assert!(
        hits.iter().any(|h| h == "issues/issue-1.md"),
        "live issue must match: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|h| h.starts_with("issues/.archive/closed.jsonl#")),
        "archived record must match: {hits:?}"
    );
}

#[test]
fn search_tags_single_tag_doc_regression() {
    // Regression: a doc with exactly one tag must still match
    // `tags:<tag>` (plain-string and single-item sequence forms).
    let vault = init_vault("tags-single-doc");
    write_markdown(
        &vault.docs_dir().join("fresh-eyes.md"),
        "id: NASK-eeee\ntitle: Fresh Eyes\ntype: doc\ntags: fresh-eyes\n",
        "# Fresh Eyes\n\nBody.\n",
    );
    index::build(&vault).unwrap();

    assert_eq!(
        dsl_search(&vault, "tags:fresh-eyes"),
        vec!["docs/fresh-eyes.md"],
        "single plain-string tag must match"
    );
}

// ---------------------------------------------------------------------------
// The index title falls back to the first body H1 before the file stem,
// so a manifest-title-optional doc is searchable by its H1-derived title
// ---------------------------------------------------------------------------

#[test]
fn title_optional_doc_index_title_prefers_first_h1() {
    let vault = init_vault("title-fallback");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: optional\n",
    )
    .unwrap();
    // A title-less doc whose H1 is the only title source.
    write_markdown(
        &vault.docs_dir().join("titleless.md"),
        "id: NASK-ab12\ntype: doc\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n",
        "# Zebra migrations\n\nSome body.\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();

    // `title:zebra` resolves through the H1-derived title field.
    let hits = index.search("title:zebra", None, None, 20).unwrap();
    assert!(
        hit_paths(&hits).contains(&"docs/titleless.md".to_string()),
        "title:zebra must hit the title-less doc via its H1: {:?}",
        hit_paths(&hits)
    );
    let hit = hits
        .iter()
        .find(|hit| hit.path.ends_with("titleless.md"))
        .unwrap();
    assert_eq!(
        hit.title, "Zebra migrations",
        "indexed title must be the H1"
    );

    // The stem-only title must NOT be the indexed title (control).
    let misses = index.search("title:titleless", None, None, 20).unwrap();
    assert!(
        hit_paths(&misses).is_empty(),
        "stem must not be the indexed title: {:?}",
        hit_paths(&misses)
    );
}

// ---------------------------------------------------------------------------
// code:/links:/heading: member-match — the structure fields are
// multi-valued (one term per value), so each value matches individually.
// ---------------------------------------------------------------------------

/// The legacy v1 managed-`## Comments` shape (`render_block` is
/// `pub(crate)`, so the retired fenced YAML block is reproduced here
/// verbatim).
fn managed_comments_block() -> String {
    "## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-08-10T00:00:00Z\"\n  body: \"First note\"\n```\n"
        .to_string()
}

#[test]
fn search_code_matches_each_language_of_multi_lang_doc() {
    // Two fences must index as one term per language, never one
    // comma-joined string — so `code:rust` and `code:python` both match.
    let vault = init_vault("code-multi-lang");
    write_markdown(
        &vault.docs_dir().join("polyglot.md"),
        "id: NASK-ffff\ntitle: Polyglot\ntype: doc\n",
        "# Polyglot\n\n```rust\nfn main() {}\n```\n\n```python\nprint('hi')\n```\n",
    );
    index::build(&vault).unwrap();

    assert_eq!(
        dsl_search(&vault, "code:rust"),
        vec!["docs/polyglot.md"],
        "each language must member-match: rust"
    );
    assert_eq!(
        dsl_search(&vault, "code:python"),
        vec!["docs/polyglot.md"],
        "each language must member-match: python"
    );
    // Comma-OR expansion: either language, order-independent.
    assert_eq!(
        dsl_search(&vault, "code:rust,python"),
        vec!["docs/polyglot.md"],
        "comma-OR must match"
    );
    assert_eq!(
        dsl_search(&vault, "code:python,rust"),
        vec!["docs/polyglot.md"],
        "comma-OR is order-independent"
    );
    // The codeblock: alias carries the same semantics.
    assert_eq!(
        dsl_search(&vault, "codeblock:python"),
        vec!["docs/polyglot.md"],
        "codeblock: alias must member-match"
    );
    assert!(
        dsl_search(&vault, "code:go").is_empty(),
        "an absent language must not match"
    );
}

#[test]
fn search_links_matches_each_target_of_multi_link_doc() {
    // 2+ wikilink targets must index as one term per target, so the
    // per-target `links:[[t]]` queries match multi-link docs.
    let vault = init_vault("links-multi");
    write_markdown(
        &vault.docs_dir().join("hub.md"),
        "id: NASK-bbbb\ntitle: Hub\ntype: doc\n",
        "# Hub\n\nSee [[NASK-aaaa]] and [[NASK-cccc]].\n",
    );
    index::build(&vault).unwrap();

    assert_eq!(
        dsl_search(&vault, "links:[[NASK-aaaa]]"),
        vec!["docs/hub.md"],
        "first target must member-match"
    );
    assert_eq!(
        dsl_search(&vault, "links:[[NASK-cccc]]"),
        vec!["docs/hub.md"],
        "second target must member-match"
    );
    assert!(
        dsl_search(&vault, "links:[[NASK-dddd]]").is_empty(),
        "an absent target must not match"
    );
}

#[test]
fn search_code_matches_managed_comments_yaml_doc() {
    // A doc with a rust fence AND a managed `## Comments` section
    // carrying a legacy fenced yaml block: each fence language must
    // match individually.
    let vault = init_vault("code-comments-yaml");
    write_markdown(
        &vault.docs_dir().join("commented.md"),
        "id: NASK-8888\ntitle: Commented\ntype: doc\n",
        "# Commented\n\n```rust\nfn main() {}\n```\n\n",
    );
    let path = vault.docs_dir().join("commented.md");
    let body = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{body}{}", managed_comments_block())).unwrap();
    index::build(&vault).unwrap();

    assert_eq!(
        dsl_search(&vault, "code:yaml"),
        vec!["docs/commented.md"],
        "the managed-Comments yaml fence must member-match"
    );
    assert_eq!(
        dsl_search(&vault, "code:rust"),
        vec!["docs/commented.md"],
        "the doc's own fence must still match"
    );
}

#[test]
fn search_structure_fields_ignore_the_managed_comments_span() {
    // A managed doc's `## Comments` span is comment content: its links
    // are not `links:` targets and its headings — the element headings
    // and any heading lines in comment bodies — are not `heading:` terms.
    // The `## Comments` heading itself stays, and `body`/`code` keep the
    // span (comment text and fenced blocks inside comment bodies stay
    // indexed).
    let vault = init_vault("span-scope-doc");
    write_markdown(
        &vault.docs_dir().join("scoped.md"),
        "id: NASK-1111\ntitle: Scoped\ntype: doc\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n",
        "# Scoped\n\n## Real Heading\n\nOutside link: [[NASK-other]].\n\n```rust\nfn main() {}\n```\n\n## Comments\n\n### comment-c1\n\ntester <t@example.com>, 2026-10-12T20:13:32Z\n\nSpan link: [[NASK-target]].\n\n### in-body heading\n\nComment text mentions zebra.\n\n```yaml\nspan: true\n```\n",
    );
    index::build(&vault).unwrap();

    assert!(
        dsl_search(&vault, "links:[[NASK-target]]").is_empty(),
        "a link inside the span must not be a `links:` target"
    );
    assert_eq!(
        dsl_search(&vault, "links:[[NASK-other]]"),
        vec!["docs/scoped.md"],
        "an outside-span link stays a `links:` target"
    );
    assert!(
        dsl_search(&vault, "heading:comment-c1").is_empty(),
        "an element heading must not be a `heading:` term"
    );
    assert!(
        dsl_search(&vault, "heading:\"in-body heading\"").is_empty(),
        "a heading line in a comment body must not be a `heading:` term"
    );
    assert_eq!(
        dsl_search(&vault, "heading:\"Real Heading\""),
        vec!["docs/scoped.md"],
        "a real heading stays a `heading:` term"
    );
    assert_eq!(
        dsl_search(&vault, "heading:Comments"),
        vec!["docs/scoped.md"],
        "the `## Comments` heading itself stays"
    );
    assert_eq!(
        dsl_search(&vault, "code:yaml"),
        vec!["docs/scoped.md"],
        "a fenced block in a comment body stays indexed"
    );
    assert_eq!(
        dsl_search(&vault, "code:rust"),
        vec!["docs/scoped.md"],
        "the doc's own fence stays indexed"
    );
    assert_eq!(
        dsl_search(&vault, "zebra"),
        vec!["docs/scoped.md"],
        "comment text stays searchable as full text"
    );
}

#[test]
fn search_structure_fields_ignore_the_managed_comments_span_on_live_issues() {
    // The live-issue path rides the same builder as docs: the span's
    // links and headings are scoped out of the structural member fields,
    // while the Description and `## Comments` headings stay and
    // `body`/`code` keep the span.
    let vault = init_vault("span-scope-issue");
    let mut issue = nask_core::issue::create_issue(
        &vault,
        "Issue Span",
        Some("Outside link: [[NASK-other]].\n\n```rust\nfn main() {}\n```"),
    )
    .unwrap();
    issue
        .add_comment(
            "Span link: [[NASK-target]].\n\n### in-body heading\n\nComment text mentions zebra.\n\n```python\nprint('span')\n```",
            "tester",
            "2026-10-12T20:13:32Z",
            None,
        )
        .unwrap();
    let path = nask_core::issue::write_issue(&vault, &issue).unwrap();
    let relative = path
        .strip_prefix(&vault.root)
        .unwrap()
        .display()
        .to_string();
    index::build(&vault).unwrap();

    assert!(
        dsl_search(&vault, "links:[[NASK-target]]").is_empty(),
        "a link inside the span must not be a `links:` target: {relative}"
    );
    assert_eq!(
        dsl_search(&vault, "links:[[NASK-other]]"),
        vec![relative.clone()],
        "an outside-span link stays a `links:` target"
    );
    assert!(
        dsl_search(&vault, "heading:comment-c1").is_empty(),
        "an element heading must not be a `heading:` term"
    );
    assert!(
        dsl_search(&vault, "heading:\"in-body heading\"").is_empty(),
        "a heading line in a comment body must not be a `heading:` term"
    );
    assert_eq!(
        dsl_search(&vault, "heading:Description"),
        vec![relative.clone()],
        "the `## Description` heading stays"
    );
    assert_eq!(
        dsl_search(&vault, "heading:Comments"),
        vec![relative.clone()],
        "the `## Comments` heading itself stays"
    );
    assert_eq!(
        dsl_search(&vault, "code:python"),
        vec![relative.clone()],
        "a fenced block in a comment body stays indexed"
    );
    assert_eq!(
        dsl_search(&vault, "code:rust"),
        vec![relative.clone()],
        "the description's own fence stays indexed"
    );
    assert_eq!(
        dsl_search(&vault, "zebra"),
        vec![relative],
        "comment text stays searchable as full text"
    );
}

#[test]
fn search_links_keep_a_plain_files_user_comments_links() {
    // A file without the nask doc markers owns no managed span: its user
    // `## Comments` section is ordinary content, so its links and heading
    // lines stay in the structural member fields (the classification is
    // kind-correct, never a blanket heading-name mask).
    let vault = init_vault("span-scope-plain");
    write_markdown(
        &vault.docs_dir().join("notes.md"),
        "title: Notes\n",
        "# Notes\n\n## Comments\n\n### user-heading\n\nPlain text with [[plain-target]].\n",
    );
    index::build(&vault).unwrap();

    assert_eq!(
        dsl_search(&vault, "links:[[plain-target]]"),
        vec!["docs/notes.md"],
        "a plain file's user-Comments link stays a `links:` target"
    );
    assert_eq!(
        dsl_search(&vault, "heading:user-heading"),
        vec!["docs/notes.md"],
        "a plain file's user-Comments heading line stays a `heading:` term"
    );
}

#[test]
fn search_heading_matches_each_heading_of_multi_heading_doc() {
    // Per-heading member match: `heading:<term>` must match a doc
    // containing that heading — not only a doc whose entire space-joined
    // heading list equals the term.
    let vault = init_vault("heading-multi");
    write_markdown(
        &vault.docs_dir().join("structured.md"),
        "id: NASK-7777\ntitle: Structured\ntype: doc\n",
        "# Architecture\n\n## Context\n\n## Decision\n\nBody.\n",
    );
    index::build(&vault).unwrap();

    for term in ["Architecture", "Context", "Decision"] {
        assert_eq!(
            dsl_search(&vault, &format!("heading:{term}")),
            vec!["docs/structured.md"],
            "heading:{term} must member-match"
        );
        assert_eq!(
            dsl_search(&vault, &format!("section:{term}")),
            vec!["docs/structured.md"],
            "section:{term} must member-match"
        );
    }
    assert!(
        dsl_search(&vault, "heading:Absent").is_empty(),
        "an absent heading must not match"
    );
    // Quoted values (grammar unchanged) keep member-matching.
    assert_eq!(
        dsl_search(&vault, "section:\"Decision\""),
        vec!["docs/structured.md"],
        "quoted section value must member-match"
    );
}

// ---------------------------------------------------------------------------
// Quoted field values hit — `title:"MCP tooling stress test"` compiles
// to a field-scoped phrase (not an empty term plus an unscoped phrase),
// and quoted exact values on STRING fields strip the quotes.
// ---------------------------------------------------------------------------

#[test]
fn search_title_quoted_phrase_matches_field_scoped() {
    let vault = init_vault("title-quoted-phrase");
    write_markdown(
        &vault.docs_dir().join("stress.md"),
        "id: NASK-8888\ntitle: MCP tooling stress test\ntype: doc\n",
        "# Other\n\nUnrelated body.\n",
    );
    write_markdown(
        &vault.docs_dir().join("body-only.md"),
        "id: NASK-8889\ntitle: Unrelated\ntype: doc\n",
        "# Notes\n\nMCP tooling stress test appears in the body only.\n",
    );
    index::build(&vault).unwrap();
    assert_eq!(
        dsl_search(&vault, "title:\"MCP tooling stress test\""),
        vec!["docs/stress.md"],
        "the quoted phrase must hit the title match AND stay scoped to the \
         title field (the body-only phrase doc must not match)"
    );
}

#[test]
fn search_quoted_exact_value_hits_structural_field() {
    let vault = init_vault("type-quoted-value");
    write_markdown(
        &vault.docs_dir().join("bug-doc.md"),
        "id: NASK-8890\ntitle: Bug doc\ntype: bug\n",
        "# Bug\n\nBody.\n",
    );
    index::build(&vault).unwrap();
    assert_eq!(
        dsl_search(&vault, "type:\"bug\""),
        vec!["docs/bug-doc.md"],
        "a quoted exact value must strip the quotes and match the field"
    );
}

#[test]
fn search_archived_record_structure_fields_are_multi_valued() {
    // Both index paths: the archived closed.jsonl records get the same
    // per-value treatment as live documents.
    let vault = init_vault("archived-structure");
    let mut issue = nask_core::issue::create_issue(
        &vault,
        "Archived Structured",
        Some("# Plan\n\n```rust\nlet x = 1;\n```\n\n```python\nx = 2\n```\n\nSee [[NASK-aaaa]].\n"),
    )
    .unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    index::build(&vault).unwrap();

    let expected = format!("issues/.archive/closed.jsonl#{}", issue.id);
    assert_eq!(
        dsl_search(&vault, "code:rust"),
        vec![expected.clone()],
        "archived rust fence must member-match"
    );
    assert_eq!(
        dsl_search(&vault, "code:python"),
        vec![expected.clone()],
        "archived python fence must member-match"
    );
    assert_eq!(
        dsl_search(&vault, "heading:Plan"),
        vec![expected.clone()],
        "archived heading must member-match"
    );
    assert_eq!(
        dsl_search(&vault, "links:[[NASK-aaaa]]"),
        vec![expected],
        "archived wikilink must member-match"
    );
}

#[test]
fn snapshot_version_8_rebuilds_old_joined_index() {
    // The SNAPSHOT_VERSION bump is the entire migration mechanism: an
    // old index still OPENS — the field names and options are unchanged
    // and multi-valuedness is per-document (invisible to `Index::open`
    // and `fields_from`), so the version bump is the ONLY mechanism
    // forcing the rebuild — without it an old index would keep silently
    // serving joined-string wrong results.
    let vault = init_vault("snapshot-v8-rebuild");
    write_markdown(
        &vault.docs_dir().join("polyglot.md"),
        "id: NASK-ffff\ntitle: Polyglot\ntype: doc\n",
        "# Polyglot\n\n```rust\nfn main() {}\n```\n\n```python\nprint('hi')\n```\n",
    );
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // Degrade the snapshot to version 7: the next search must rebuild.
    fs::write(
        vault.index_dir().join("snapshot.json"),
        "version: 7\nschema_mtime_ns: 0\narchive: []\ndirs: []\n",
    )
    .unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a v7 snapshot must trigger a rebuild on schema v8"
    );
    assert!(
        Index::open(&vault).unwrap().is_some(),
        "the old-schema index must still open — open cannot see value cardinality (the version bump is load-bearing)"
    );

    // The rebuild path (what the next search runs) restores member
    // semantics.
    let report = index::rebuild_if_needed(&vault).unwrap();
    assert!(report.is_clean());
    assert_eq!(
        dsl_search(&vault, "code:rust"),
        vec!["docs/polyglot.md"],
        "after rebuild, each language must member-match"
    );
    assert_eq!(
        dsl_search(&vault, "code:python"),
        vec!["docs/polyglot.md"],
        "after rebuild, each language must member-match"
    );
}

// ---------------------------------------------------------------------------
// Declared enum fields: indexed as sortable ordinals (schema v9)
// ---------------------------------------------------------------------------

/// The declared severity enum field, as a nask.yaml block. `priority` is
/// a frozen-core issue key, so the fixture declares the one field the
/// vault can declare.
const DECLARED_ENUMS: &str = "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Critical, Major, Minor, SeverityUnassigned]\n";

/// Overwrite the vault's nask.yaml with the minimal header plus `extra`.
fn write_nask_yaml(vault: &Vault, extra: &str) {
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        format!("version: \"1\"\nprefix: NASK\n{extra}"),
    )
    .unwrap();
}

/// The stored u64 value of `field` in the single document of `index`.
fn stored_u64(index: &Index, field: tantivy::schema::Field) -> Option<u64> {
    let reader = index.tantivy_index.reader().unwrap();
    let searcher = reader.searcher();
    let docs = searcher
        .search(
            &tantivy::query::AllQuery,
            &tantivy::collector::TopDocs::with_limit(1).order_by_score(),
        )
        .unwrap();
    let doc: TantivyDocument = searcher.doc(docs[0].1).unwrap();
    doc.get_first(field)
        .and_then(|value| tantivy::schema::Value::as_u64(&value))
}

#[test]
fn declared_enum_field_is_indexed_as_its_rank() {
    // A declared enum field carries a sortable ordinal, not just an
    // exact-match term: the declaration order is the rank order (first =
    // highest), so `Blocker` (first) ranks 4 in a five-value set.
    let vault = init_vault("declared-enum-rank");
    write_nask_yaml(&vault, DECLARED_ENUMS);
    write_markdown(
        &vault.issues_dir().join("open/NASK-aaaa.md"),
        "id: NASK-aaaa\ntitle: Blocker bug\ntype: bug\nstatus: open\npriority: PriorityUnassigned\nseverity: Blocker\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n",
        "## Description\n\nbody\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();
    let severity = index
        .fields
        .declared
        .get("severity")
        .expect("severity is a declared enum field");
    assert_eq!(
        severity.values,
        [
            "Blocker",
            "Critical",
            "Major",
            "Minor",
            "SeverityUnassigned"
        ]
    );
    assert_eq!(
        stored_u64(&index, severity.ordinal),
        Some(4),
        "the first declared value ranks highest"
    );
}

#[test]
fn declared_enum_field_absent_value_is_not_indexed() {
    // An issue that omits the declared field carries no ordinal term —
    // absence is the unassigned state, never a synthesised sentinel.
    let vault = init_vault("declared-enum-absent");
    write_nask_yaml(&vault, DECLARED_ENUMS);
    write_markdown(
        &vault.issues_dir().join("open/NASK-bbbb.md"),
        "id: NASK-bbbb\ntitle: No severity\ntype: bug\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n",
        "## Description\n\nbody\n",
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();
    let severity = index.fields.declared.get("severity").expect("declared");
    assert_eq!(stored_u64(&index, severity.ordinal), None);
}

#[test]
fn declared_enum_change_forces_a_rebuild() {
    // The declared set is part of the index schema, so a declaration
    // change (a reordered value set) must move the staleness fingerprint
    // — otherwise the index would keep serving the old ranks.
    let vault = init_vault("declared-enum-rebuild");
    write_nask_yaml(&vault, DECLARED_ENUMS);
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    write_nask_yaml(
        &vault,
        "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Minor, Major, Critical, Blocker, SeverityUnassigned]\n",
    );
    assert!(
        index::needs_rebuild(&vault),
        "a declaration change must force a rebuild"
    );
}

#[test]
fn snapshot_version_9_rebuilds_old_index() {
    // Migration: the SNAPSHOT_VERSION 8→9 bump is the entire migration —
    // declared-field ordinal fields are new schema fields, so an old
    // index cannot serve them; the bump forces the rebuild on the next
    // query.
    let vault = init_vault("snapshot-v9-rebuild");
    write_nask_yaml(&vault, DECLARED_ENUMS);
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    fs::write(
        vault.index_dir().join("snapshot.json"),
        "version: 8\nschema_mtime_ns: 0\narchive: []\ndirs: []\ndeclared: []\n",
    )
    .unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a v8 snapshot must trigger a rebuild on schema v9"
    );
}

// ---------------------------------------------------------------------------
// cross-process single-flight rebuild. Two+ processes (CLI search, MCP
// server, `doctor --fix`) can all find the same vault stale at the same
// instant and race `build()`'s remove-dir → create → commit critical
// section; the `.nask/locks/` path-keyed flock (the archive.rs
// precedent) serializes it, with a post-flock `needs_rebuild`
// double-check so the loser skips instead of rebuilding redundantly.
// ---------------------------------------------------------------------------

/// N independent process stand-ins (fresh `Vault::discover`, own
/// index-build flock) all finding the same stale vault must produce
/// exactly ONE completed build, and every caller must come back Ok.
/// The barrier makes the contention real (all threads probe staleness
/// before any of them finishes rebuilding), so a racing implementation
/// would fail two ways at once — `LockBusy` crashes (threads hitting
/// tantivy's directory lock) and build counts >> 1.
/// The keyed-lock helper keeps lock file names byte-identical — the
/// index-build flock lands at `.nask/locks/<digest>.lock` with the
/// digest computed from `index-build:{index_dir}`.
#[test]
fn index_build_lock_file_keeps_its_keyed_name() {
    use nask_core::edit_batch::version_for;

    let vault = init_vault("lock-name-pin");
    doc::create_doc(&vault, "adr", "Lock pin", Some("body")).unwrap();
    index::rebuild_per_policy(&vault, true).expect("rebuild");

    let expected = vault.root.join(".nask").join("locks").join(format!(
        "{}.lock",
        version_for(&format!("index-build:{}", vault.index_dir().display()))
    ));
    assert!(
        expected.is_file(),
        "the index-build lock file keeps its keyed name: {expected:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_rebuild_fanout_performs_exactly_one_build() {
    use std::sync::Barrier;

    const FAN_OUT: usize = 10;

    let vault = init_vault("fanout-single-flight");
    let root = vault.root.clone();
    doc::create_doc(&vault, "adr", "Zebra Quarantine", Some("quarantine body")).unwrap();

    let barrier = std::sync::Arc::new(Barrier::new(FAN_OUT + 1));
    let before = index::index_build_count(&vault);

    let handles: Vec<_> = (0..FAN_OUT)
        .map(|index| {
            let root = root.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                // Each thread is an independent process stand-in: fresh
                // discovery, its own lock file handle.
                let vault = Vault::discover(&root).unwrap();
                barrier.wait();
                index::rebuild_per_policy(&vault, true).map(|report| {
                    assert!(report.is_clean(), "process {index}: clean rebuild");
                })
            })
        })
        .collect();
    barrier.wait();
    for handle in handles {
        handle
            .join()
            .unwrap()
            .expect("every process must rebuild Ok");
    }

    assert_eq!(
        index::index_build_count(&vault) - before,
        1,
        "exactly ONE rebuild for the whole cross-process fan-out"
    );
    assert!(
        !index::needs_rebuild(&vault),
        "the single rebuild must leave the index fresh"
    );
}

/// `index::build` itself (the forced path — `doctor --fix`) also holds
/// the flock, so a forced rebuild can never interleave with a concurrent
/// policy rebuild in another process. Both complete; the index stays
/// queryable.
#[test]
fn forced_build_and_rebuild_per_policy_serialize() {
    use std::sync::Barrier;

    const FAN_OUT: usize = 8;

    let vault = init_vault("forced-build-serialization");
    let root = vault.root.clone();
    doc::create_doc(&vault, "adr", "Yak Registrar", Some("registry body")).unwrap();

    let barrier = std::sync::Arc::new(Barrier::new(FAN_OUT + 1));
    let handles: Vec<_> = (0..FAN_OUT)
        .map(|index| {
            let root = root.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                let vault = Vault::discover(&root).unwrap();
                barrier.wait();
                // Interleave forced builds (doctor --fix shape) with
                // policy rebuilds (search shape) — same flock.
                if index % 2 == 0 {
                    nask_core::index::build(&vault).map(|_| ())
                } else {
                    index::rebuild_per_policy(&vault, true).map(|_| ())
                }
            })
        })
        .collect();
    barrier.wait();
    for handle in handles {
        handle.join().unwrap().expect("every rebuild must be Ok");
    }

    assert!(
        !index::needs_rebuild(&vault),
        "interleaved forced + policy rebuilds leave the index fresh"
    );
    let opened = Index::open(&vault).unwrap();
    assert!(opened.is_some(), "the index must survive the fan-out");
}

#[test]
fn index_fingerprint_moves_when_a_segment_appears_or_is_touched() {
    let vault = init_vault("snapshot-archive-segment");
    let id = create_and_close(&vault, "Segmented zebra", "zebra body");
    index::build(&vault).unwrap();
    let md_count = index::markdown_files(&vault, &vault.issues_dir())
        .unwrap()
        .len();
    assert!(!index::needs_rebuild(&vault));
    assert_eq!(
        index::snapshot_file_count(&vault).unwrap(),
        md_count + 1,
        "one fingerprint entry for the current log"
    );

    // A sealed segment appears: one more entry, and staleness by
    // construction.
    let archive_dir = vault.issues_dir().join(".archive");
    let current = fs::read_to_string(archive_dir.join("closed.jsonl")).unwrap();
    fs::write(archive_dir.join("closed-2026-10-001.jsonl"), &current).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a new segment must stale the index"
    );
    index::build(&vault).unwrap();
    assert_eq!(
        index::snapshot_file_count(&vault).unwrap(),
        md_count + 2,
        "one fingerprint entry PER SEGMENT"
    );
    assert!(!index::needs_rebuild(&vault));

    // Touching only the segment (its size and mtime; `.archive/` is
    // excluded from the directory fingerprint) must still stale the index.
    let mut text = fs::read_to_string(archive_dir.join("closed-2026-10-001.jsonl")).unwrap();
    text.push('\n');
    fs::write(archive_dir.join("closed-2026-10-001.jsonl"), &text).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a segment edit must stale the index"
    );
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // The index document key stays logical: the hit names the current
    // log even though the record lives in a segment.
    let index = Index::open(&vault).unwrap().unwrap();
    let hits = index.search("zebra", None, None, 20).unwrap();
    let paths = hit_paths(&hits);
    assert!(
        paths
            .iter()
            .any(|path| path.contains(&format!("closed.jsonl#{id}"))),
        "the archived document key is the logical log, not the segment: {paths:?}"
    );
}

// ---------------------------------------------------------------------------
// The register as the index's third source (repo-wide managed docs)
// ---------------------------------------------------------------------------

/// Declare `key` as a `raw` register entry through the real config writer.
fn register_raw(vault: &Vault, key: &str) {
    nask_core::config_edit::set_managed_path(vault, key, "raw", &[]).expect("register entry");
}

#[test]
fn a_registered_doc_indexes_with_its_declared_type_key_title_and_body() {
    let vault = init_vault("registered-fields");
    fs::write(
        vault.root.join("README.md"),
        "# Front door\n\nZebra prose from the repository front door.\n",
    )
    .unwrap();
    register_raw(&vault, "README.md");
    index::build(&vault).unwrap();

    let index = Index::open(&vault).unwrap().expect("built");
    let hits = index.search("zebra", None, None, 20).unwrap();
    let hit = hits
        .iter()
        .find(|hit| hit.path == Path::new("README.md"))
        .unwrap_or_else(|| {
            panic!(
                "the registered doc is searchable by body: {:?}",
                hit_paths(&hits)
            )
        });
    assert_eq!(
        hit.doc_type, "raw",
        "the declared type is the document type"
    );
    assert_eq!(hit.title, "Front door", "the title is derived (first H1)");
    assert_eq!(hit.status, None, "the register entry carries no status");
    assert!(!hit.archived);

    // `scope: docs` includes a registered doc because it is a doc.
    let docs = index
        .search_scoped("zebra", index::SearchScope::Docs, None, None, None, 20)
        .unwrap();
    assert!(
        docs.iter().any(|hit| hit.path == Path::new("README.md")),
        "a registered doc is in the docs scope: {:?}",
        hit_paths(&docs)
    );
    // The declared type is filterable as the document type.
    let raw = index
        .search_scoped("", index::SearchScope::Docs, Some("raw"), None, None, 20)
        .unwrap();
    assert!(
        raw.iter().any(|hit| hit.path == Path::new("README.md")),
        "the declared type filters: {:?}",
        hit_paths(&raw)
    );
}

#[test]
fn the_index_heals_a_registered_file_change_add_and_move() {
    let vault = init_vault("registered-heal");
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Front door\n\nzebra body\n").unwrap();
    register_raw(&vault, "README.md");
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    // CHANGE: one stat per registered file carries the edit.
    fs::write(&readme, "# Front door\n\nyak body\n").unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "an in-place edit of a registered file stales the index"
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();
    assert!(
        index
            .search("yak", None, None, 20)
            .unwrap()
            .iter()
            .any(|hit| hit.path == Path::new("README.md"))
    );
    assert!(
        index.search("zebra", None, None, 20).unwrap().is_empty(),
        "the rebuilt index serves the new body only"
    );

    // ADD: a second registered file joins the scan.
    fs::create_dir_all(vault.root.join(".github")).unwrap();
    fs::write(
        vault.root.join(".github/PULL_REQUEST_TEMPLATE.md"),
        "# Pull requests\n\nnarwhal guidance\n",
    )
    .unwrap();
    register_raw(&vault, ".github/PULL_REQUEST_TEMPLATE.md");
    assert!(
        index::needs_rebuild(&vault),
        "an added register entry stales the index"
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();
    assert!(
        index
            .search("narwhal", None, None, 20)
            .unwrap()
            .iter()
            .any(|hit| hit.path == Path::new(".github/PULL_REQUEST_TEMPLATE.md"))
    );

    // MOVE: the file moves and the entry follows; the stale path leaves.
    fs::rename(&readme, vault.root.join("GUIDE.md")).unwrap();
    nask_core::config_edit::remove_managed_path(&vault, "README.md", &[]).unwrap();
    register_raw(&vault, "GUIDE.md");
    assert!(
        index::needs_rebuild(&vault),
        "a registered move stales the index"
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();
    let paths = hit_paths(&index.search("yak", None, None, 20).unwrap());
    assert_eq!(paths, vec!["GUIDE.md".to_string()], "{paths:?}");
}

#[test]
fn the_index_heals_a_docs_tree_move_at_any_depth() {
    let vault = init_vault("docs-move-heal");
    let from = vault.docs_dir().join("a/zebra.md");
    fs::create_dir_all(from.parent().unwrap()).unwrap();
    fs::write(
        &from,
        "---\nid: NASK-move001\ntype: doc\ntitle: Zebra\n---\n\n# Zebra\n\nbody\n",
    )
    .unwrap();
    index::build(&vault).unwrap();
    assert!(!index::needs_rebuild(&vault));

    let to = vault.docs_dir().join("b/zebra.md");
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::rename(&from, &to).unwrap();
    assert!(
        index::needs_rebuild(&vault),
        "a move at any depth bumps the two directories' fingerprints"
    );
    index::build(&vault).unwrap();
    let index = Index::open(&vault).unwrap().unwrap();
    let paths = hit_paths(&index.search("zebra", None, None, 20).unwrap());
    assert_eq!(paths, vec!["docs/b/zebra.md".to_string()], "{paths:?}");
}

#[test]
fn a_registered_doc_ignores_a_stale_frontmatter_block() {
    let vault = init_vault("registered-stale-block");
    fs::write(
        vault.root.join("README.md"),
        "---\nid: NASK-stale01\ntype: adr\nstatus: accepted\n\
         title: Stale title\nrelated_issues: [NASK-other1]\n---\n\n\
         # Front door\n\nZebra prose.\n",
    )
    .unwrap();
    register_raw(&vault, "README.md");
    index::build(&vault).unwrap();

    let index = Index::open(&vault).unwrap().expect("built");
    let hits = index.search("zebra", None, None, 20).unwrap();
    let hit = hits
        .iter()
        .find(|hit| hit.path == Path::new("README.md"))
        .expect("the registered doc");
    assert_eq!(hit.doc_type, "raw", "the entry's type wins the stale block");
    assert_eq!(
        hit.title, "Stale title",
        "the graph and the index share one title fallback (frontmatter, H1, stem)"
    );
    assert_eq!(hit.status, None, "the entry carries no status");
    let stale_type = index
        .search_scoped("", index::SearchScope::Docs, Some("adr"), None, None, 20)
        .unwrap();
    assert!(
        stale_type.is_empty(),
        "the stale frontmatter type is not indexed: {:?}",
        hit_paths(&stale_type)
    );
    let stale_status = index
        .search_scoped(
            "",
            index::SearchScope::All,
            None,
            None,
            Some("accepted"),
            20,
        )
        .unwrap();
    assert!(
        stale_status.is_empty(),
        "the stale frontmatter status is not indexed: {:?}",
        hit_paths(&stale_status)
    );
}
