// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The unified `read` view engine.
//!
//! Contract under test:
//! - [`unified::read_view`] switches the ONE `read` surface over the
//!   view catalogue: `full` (the unchanged numbered read of ANY target),
//!   the map/slice/traversal views, and the structured views absorbing
//!   the retired `doc_read` family (`meta` = frontmatter get+list +
//!   doc/issue metadata; `section`; `table`; `toc`; `links`).
//! - Every view-switched payload is rendered OVER the existing readers
//!   (the numbered read seam, `edit_ops::section_read`/`table_rows`,
//!   `heading::toc_*`, `graph::build_vault_graph`) — no re-implementations.
//! - `meta` serves doc and live-issue targets; the kind-limited views
//!   refuse loudly per their recorded reason: `toc` is doc-only (no
//!   auto-TOC subject), and `links` refuses a target outside its served
//!   kinds — the graph holds one node per Markdown file under `docs/` and
//!   `issues/` plus files declared in the `managed_paths:` register
//!   (archived records hydrate as nodes), while the view serves imported
//!   docs (docs-tree documents and registered files), live issues, and
//!   archived issues. `section`/`table` serve docs, live and archived
//!   issues, and plain Markdown through one canonical-text resolution.
//!   Per-view params reject misuse loudly instead of being silently
//!   ignored.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fmt::Write as _;
use std::fs;

use nask_core::unified::{ReadView, ReadViewOptions, read, read_view};

use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-readview-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

fn write_doc(vault: &Vault, relative: &str, text: &str) {
    let path = vault.root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).unwrap();
    fs::write(path, text).unwrap();
}

fn create_issue(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    nask_core::issue::create_issue(vault, title, None).expect("create issue")
}

fn archive_an_issue(vault: &Vault, title: &str) -> String {
    let mut issue = create_issue(vault, title);
    issue
        .close("archived for test", "2026-08-04T10:00:00Z", false)
        .expect("close issue");
    nask_core::issue::write_issue(vault, &issue).expect("write closed issue");
    issue.id
}

/// A doc with frontmatter (including the optional `status`), nested
/// sections, a GFM table, and a dangling wikilink — one fixture that
/// exercises every view.
fn views_doc() -> String {
    "---\nid: NASK-rrrr00\ntype: doc\ntitle: Views\nstatus: draft\ncreated: \"2026-08-20T10:00:00Z\"\nupdated: \"2026-08-20T10:00:00Z\"\n---\n\n# Views\n\n## Alpha\n\nAlpha body.\n\n### Nested\n\nNested body.\n\n## Data\n\n| Name | Qty |\n| --- | --- |\n| alpha | 1 |\n| beta | 2 |\n\n## References\n\n[[NASK-ssss00]]\n".to_string()
}

/// A research-note with a category (the retired `doc_category_get`
/// domain).
fn research_note() -> String {
    "---\nid: NASK-nnnn00\ntype: research-note\ntitle: Note\ncategory: projects\ncreated: \"2026-08-20T10:00:00Z\"\nupdated: \"2026-08-20T10:00:00Z\"\n---\n\n# Note\n\nBody.\n".to_string()
}

// ---------------------------------------------------------------------------
// view=full — the unchanged numbered read
// ---------------------------------------------------------------------------

#[test]
fn full_view_matches_the_unified_read_for_docs_and_issues() {
    let vault = temp_vault("full");
    write_doc(&vault, "docs/views.md", &views_doc());
    let issue = create_issue(&vault, "Tracked");

    for target in ["views", &issue.id] {
        let expected = read(
            &vault,
            target,
            nask_core::unified::UnifiedReadOptions::default(),
        )
        .expect("unified read");
        let actual = read_view(&vault, target, ReadView::Full, &ReadViewOptions::default())
            .expect("full view");
        match actual {
            nask_core::unified::ReadViewResult::Full(numbered) => {
                let actual = serde_json::to_value(&numbered).unwrap();
                let expected = serde_json::to_value(&expected).unwrap();
                assert_eq!(
                    actual, expected,
                    "full view must render the unchanged numbered read for {target}"
                );
            }
            other => panic!("full view must carry the numbered read, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// view=meta — frontmatter get+list + category + doc metadata
// ---------------------------------------------------------------------------

#[test]
fn meta_view_returns_metadata_frontmatter_inventory_and_version() {
    let vault = temp_vault("meta");
    write_doc(&vault, "docs/views.md", &views_doc());

    let out = match read_view(&vault, "views", ReadView::Meta, &ReadViewOptions::default())
        .expect("meta view")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some("NASK-rrrr00"));
    assert!(out.path.ends_with("docs/views.md"), "{}", out.path);
    assert_eq!(out.doc_type, "doc");
    assert_eq!(out.title, "Views");
    assert_eq!(out.status.as_deref(), Some("draft"));
    assert!(out.version.starts_with("sha256:"), "{}", out.version);
    // The merged frontmatter payload: every field in key order, each
    // carrying its YAML-serialized value (the retired get's value
    // rendering AND the retired list's inventory in one structure).
    let keys: Vec<&str> = out.fields.iter().map(|field| field.key.as_str()).collect();
    assert_eq!(
        keys,
        vec!["id", "type", "title", "status", "created", "updated"]
    );
    let status = out
        .fields
        .iter()
        .find(|field| field.key == "status")
        .expect("status field present");
    assert_eq!(status.value, "draft");
    // Non-research-note docs carry no category (absent, not an error).
    assert_eq!(out.category, None);
}

#[test]
fn meta_view_reports_research_note_category_and_serves_the_get_lookup() {
    let vault = temp_vault("meta-category");
    write_doc(&vault, "docs/research/projects/note.md", &research_note());

    let out = match read_view(&vault, "note", ReadView::Meta, &ReadViewOptions::default())
        .expect("meta view")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(out.category.as_deref(), Some("projects"));
    // The retired doc_frontmatter_get need: look the key up in the
    // inventory — present + value. `missing` keys are absent entries.
    let category = out
        .fields
        .iter()
        .find(|field| field.key == "category")
        .expect("category field present");
    assert_eq!(category.value, "projects");
    assert!(
        !out.fields.iter().any(|field| field.key == "nope"),
        "a missing field is an absent inventory entry (present:false semantics)"
    );
}

#[test]
fn meta_view_serves_live_issues_with_the_raw_frontmatter_inventory() {
    let vault = temp_vault("meta-issue");
    let issue = create_issue(&vault, "Inventory issue");
    // Rewrite the file with a hand-chosen field order plus a hand-added
    // field: the inventory must read the RAW block — every field, in
    // source order, custom fields included (the O1 contract; the doc
    // `meta` parity).
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    fs::write(
        &path,
        format!(
            "---\nlabels:\n  - \"zeta\"\nsprint: 12\nid: \"{}\"\ntitle: \"Inventory issue\"\n\
             type: task\nstatus: in_progress\npriority: High\n\
             created_at: \"2026-08-20T10:00:00Z\"\nupdated_at: \"2026-08-20T10:00:00Z\"\n---\n\n\
             ## Description\n\nBody.\n",
            issue.id
        ),
    )
    .unwrap();

    let out = match read_view(
        &vault,
        &issue.id,
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .expect("the meta view serves a live issue")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some(issue.id.as_str()));
    assert!(
        out.path.contains("issues/") && out.path.contains(&issue.id),
        "the served path is the issue file: {}",
        out.path
    );
    assert_eq!(out.doc_type, "task");
    assert_eq!(out.title, "Inventory issue");
    assert_eq!(out.status.as_deref(), Some("in_progress"));
    // The category is a research-note concept: absent for issues.
    assert_eq!(out.category, None);
    assert!(out.version.starts_with("sha256:"), "{}", out.version);
    let keys: Vec<&str> = out.fields.iter().map(|field| field.key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "labels",
            "sprint",
            "id",
            "title",
            "type",
            "status",
            "priority",
            "created_at",
            "updated_at"
        ],
        "every raw field in source order, custom fields included"
    );
    let sprint = out
        .fields
        .iter()
        .find(|field| field.key == "sprint")
        .expect("the hand-added field survives");
    assert_eq!(sprint.value, "12");
}

// ---------------------------------------------------------------------------
// view=section / view=table — rendered over the existing scanners
// ---------------------------------------------------------------------------

#[test]
fn section_view_returns_section_markdown_and_rejects_missing_paths() {
    let vault = temp_vault("section");
    write_doc(&vault, "docs/views.md", &views_doc());

    // Root-anchored: the first segment matches the level-1 `# Views`
    // heading (the retired doc_section_read semantics — section_by_path).
    let options = ReadViewOptions {
        section: vec!["Views".to_string(), "Alpha".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "views", ReadView::Section, &options).expect("section view") {
        nask_core::unified::ReadViewResult::Section(section) => section,
        other => panic!("section view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some("NASK-rrrr00"));
    // Children are included (### Nested under ## Alpha): the section
    // runs from its heading to the next same-or-higher heading.
    assert_eq!(
        out.content,
        "## Alpha\n\nAlpha body.\n\n### Nested\n\nNested body.\n\n"
    );
    assert!(out.version.starts_with("sha256:"), "{}", out.version);

    // A path matching no section errors loudly (the retired tool's
    // contract; empty paths included).
    let options = ReadViewOptions {
        section: vec!["Nope".to_string()],
        ..ReadViewOptions::default()
    };
    assert!(
        read_view(&vault, "views", ReadView::Section, &options).is_err(),
        "an unmatched section path errors"
    );
    // The default (empty) section targets the doc root and returns the
    // body content — never `section not found: []`.
    match read_view(
        &vault,
        "views",
        ReadView::Section,
        &ReadViewOptions::default(),
    )
    .expect("the empty section path reads the doc root")
    {
        nask_core::unified::ReadViewResult::Section(root) => {
            assert!(
                root.content.contains("# Views"),
                "root content: {}",
                root.content
            );
        }
        other => panic!("section view payload expected, got {other:?}"),
    }
}

#[test]
fn table_view_returns_header_rows_and_slices_rows_loudly() {
    let vault = temp_vault("table");
    write_doc(&vault, "docs/views.md", &views_doc());

    let options = ReadViewOptions {
        section: vec!["Views".to_string(), "Data".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "views", ReadView::Table, &options).expect("table view") {
        nask_core::unified::ReadViewResult::Table(table) => table,
        other => panic!("table view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some("NASK-rrrr00"));
    assert_eq!(out.header, vec!["Name", "Qty"]);
    assert_eq!(out.rows, vec![vec!["alpha", "1"], vec!["beta", "2"]]);
    assert!(out.version.starts_with("sha256:"), "{}", out.version);

    // The optional data-row range slices rows (1-based, inclusive) —
    // default (None) keeps the retired whole-table shape.
    let options = ReadViewOptions {
        section: vec!["Views".to_string(), "Data".to_string()],
        rows: Some((2, 2)),
        ..ReadViewOptions::default()
    };
    let out = read_view(&vault, "views", ReadView::Table, &options).expect("table view");
    let nask_core::unified::ReadViewResult::Table(table) = out else {
        panic!("table payload");
    };
    assert_eq!(table.rows, vec![vec!["beta", "2"]]);

    // Out-of-bounds and degenerate ranges are loud, naming the count.
    for rows in [Some((5, 6)), Some((0, 1)), Some((2, 1))] {
        let options = ReadViewOptions {
            section: vec!["Views".to_string(), "Data".to_string()],
            rows,
            ..ReadViewOptions::default()
        };
        let error = read_view(&vault, "views", ReadView::Table, &options)
            .expect_err("bad row range must be loud");
        assert!(
            error.to_string().contains("row"),
            "the error names the row problem: {error}"
        );
    }

    // A section with no table errors loudly (retired contract).
    let options = ReadViewOptions {
        section: vec!["Views".to_string(), "Alpha".to_string()],
        ..ReadViewOptions::default()
    };
    assert!(read_view(&vault, "views", ReadView::Table, &options).is_err());
}

// ---------------------------------------------------------------------------
// view=toc / view=links — computed over the heading/graph readers
// ---------------------------------------------------------------------------

#[test]
fn toc_view_returns_entries_block_and_present_flag() {
    let vault = temp_vault("toc");
    write_doc(&vault, "docs/views.md", &views_doc());

    let out = match read_view(&vault, "views", ReadView::Toc, &ReadViewOptions::default())
        .expect("toc view")
    {
        nask_core::unified::ReadViewResult::Toc(toc) => toc,
        other => panic!("toc view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some("NASK-rrrr00"));
    let titles: Vec<&str> = out
        .entries
        .iter()
        .map(|entry| entry.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Alpha", "Nested", "Data", "References"]);
    assert_eq!(out.entries[1].level, 3);
    assert!(out.block.contains("- [Alpha](#alpha)"), "{}", out.block);
    assert!(!out.present, "the fixture carries no TOC section");
    // A doc without a TOC gets loud, actionable guidance.
    assert!(
        !out.note.is_empty(),
        "a missing TOC is explained loudly: {:?}",
        out.note
    );
    assert!(
        out.note.contains("edit") && out.note.contains("toc"),
        "the note names the insertion path and the toggle: {:?}",
        out.note
    );
    assert!(out.version.starts_with("sha256:"), "{}", out.version);
}

#[test]
fn toc_view_note_is_empty_when_the_doc_has_a_toc() {
    let vault = temp_vault("toc-present");
    write_doc(
        &vault,
        "docs/with-toc.md",
        &format!(
            "{}\n## Table of Contents\n\n- [Alpha](#alpha)\n",
            views_doc()
        ),
    );

    let out = match read_view(
        &vault,
        "with-toc",
        ReadView::Toc,
        &ReadViewOptions::default(),
    )
    .expect("toc view")
    {
        nask_core::unified::ReadViewResult::Toc(toc) => toc,
        other => panic!("toc view payload expected, got {other:?}"),
    };
    assert!(out.present, "the fixture carries a TOC section");
    assert!(
        out.note.is_empty(),
        "no note when the TOC is present: {:?}",
        out.note
    );
}

#[test]
fn links_view_returns_the_graph_fields() {
    let vault = temp_vault("links");
    write_doc(&vault, "docs/views.md", &views_doc());

    let out = match read_view(
        &vault,
        "views",
        ReadView::Links,
        &ReadViewOptions::default(),
    )
    .expect("links view")
    {
        nask_core::unified::ReadViewResult::Links(links) => links,
        other => panic!("links view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some("NASK-rrrr00"));
    assert_eq!(out.title, "Views");
    // The wikilink resolves to no node: dangling, not forward.
    assert_eq!(out.forward, Vec::<String>::new());
    assert_eq!(out.backlinks, Vec::<String>::new());
    assert_eq!(out.dangling, vec!["NASK-ssss00"]);
    // Identical values to the graph fns the retired tool read from.
    let graph = nask_core::graph::build_vault_graph(&vault).expect("graph");
    assert_eq!(out.forward, graph.forward_links("docs/views.md"));
    assert_eq!(out.backlinks, graph.backlinks("docs/views.md"));
    assert_eq!(out.dangling, graph.dangling_links("docs/views.md"));
    assert_eq!(out.orphans, graph.is_orphan("docs/views.md"));
}

// ---------------------------------------------------------------------------
// The per-view kind matrix: `section`/`table` serve every kind,
// `links` serves the graph's node kinds, `toc` and `meta` are
// kind-limited with a recorded reason per view.
// ---------------------------------------------------------------------------

/// An issue carrying sections and a table (the canonical-text fixture
/// for the extended views).
fn issue_with_sections(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    let mut issue = create_issue(vault, title);
    issue.body = "## Alpha\n\nAlpha body.\n\n### Nested\n\nNested body.\n\n## Data\n\n\
                  | Name | Qty |\n| --- | --- |\n| alpha | 1 |\n| beta | 2 |\n"
        .to_string();
    nask_core::issue::write_issue(vault, &issue).expect("write issue body");
    issue
}

/// Close and archive a specific issue (the fixture's own, not a fresh
/// one), returning the archived id.
fn archive_issue(vault: &Vault, mut issue: nask_core::issue::Issue) -> String {
    issue
        .close("archived for test", "2026-08-04T10:00:00Z", false)
        .expect("close issue");
    nask_core::issue::write_issue(vault, &issue).expect("write closed issue");
    issue.id
}

#[test]
fn section_and_table_serve_live_issues_through_one_canonical_resolution() {
    let vault = temp_vault("serve-issue");
    let issue = issue_with_sections(&vault, "Tracked");

    // section: the rendered issue is the canonical text; the path
    // addresses its headings like any document.
    let options = ReadViewOptions {
        section: vec!["Alpha".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, &issue.id, ReadView::Section, &options).expect("section") {
        nask_core::unified::ReadViewResult::Section(section) => section,
        other => panic!("section payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some(issue.id.as_str()));
    assert!(out.content.contains("Alpha body."), "{}", out.content);
    assert!(
        out.content.contains("Nested body."),
        "children ride along: {}",
        out.content
    );
    // The version token is the issue's own canonical token.
    let live = nask_core::issue::read_issue(&vault, &issue.id).expect("re-read");
    assert_eq!(out.version, live.version());

    // table: the same resolution, structured rows out.
    let options = ReadViewOptions {
        section: vec!["Data".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, &issue.id, ReadView::Table, &options).expect("table") {
        nask_core::unified::ReadViewResult::Table(table) => table,
        other => panic!("table payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some(issue.id.as_str()));
    assert_eq!(out.header, vec!["Name", "Qty"]);
    assert_eq!(out.rows, vec![vec!["alpha", "1"], vec!["beta", "2"]]);

    // A path matching no section still errors loudly on an issue.
    let options = ReadViewOptions {
        section: vec!["Nope".to_string()],
        ..ReadViewOptions::default()
    };
    assert!(read_view(&vault, &issue.id, ReadView::Section, &options).is_err());
}

#[test]
fn section_and_table_serve_archived_records_and_plain_markdown() {
    let vault = temp_vault("serve-archived-plain");
    let issue = issue_with_sections(&vault, "Tracked");
    let issue_id = issue.id.clone();
    let archived = archive_issue(&vault, issue);
    write_doc(
        &vault,
        "notes/plain.md",
        "# Plain\n\n## Alpha\n\nplain alpha\n\n## Data\n\n| Name | Qty |\n| --- | --- |\n| p | 9 |\n",
    );

    // The archived record: its rendered form is the canonical text.
    let options = ReadViewOptions {
        section: vec!["Alpha".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, &archived, ReadView::Section, &options).expect("section") {
        nask_core::unified::ReadViewResult::Section(section) => section,
        other => panic!("section payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some(archived.as_str()));
    assert!(out.content.contains("Alpha body."), "{}", out.content);

    let options = ReadViewOptions {
        section: vec!["Data".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, &archived, ReadView::Table, &options).expect("table") {
        nask_core::unified::ReadViewResult::Table(table) => table,
        other => panic!("table payload expected, got {other:?}"),
    };
    assert_eq!(out.rows, vec![vec!["alpha", "1"], vec!["beta", "2"]]);

    // Plain Markdown: the raw text is the canonical text; no id rides
    // the payload (a plain target has none).
    let options = ReadViewOptions {
        section: vec!["Alpha".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "notes/plain.md", ReadView::Section, &options)
        .expect("plain section")
    {
        nask_core::unified::ReadViewResult::Section(section) => section,
        other => panic!("section payload expected, got {other:?}"),
    };
    assert_eq!(out.id, None, "plain Markdown carries no id");
    assert_eq!(out.content, "## Alpha\n\nplain alpha\n\n");
    assert!(out.version.starts_with("sha256:"), "{}", out.version);

    let options = ReadViewOptions {
        section: vec!["Data".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "notes/plain.md", ReadView::Table, &options)
        .expect("plain table")
    {
        nask_core::unified::ReadViewResult::Table(table) => table,
        other => panic!("table payload expected, got {other:?}"),
    };
    assert_eq!(out.id, None);
    assert_eq!(out.rows, vec![vec!["p", "9"]]);

    // The issue itself stays addressable after archiving only through
    // the archive record (the live file compacted away).
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue_id).is_err(),
        "the fixture's live file compacted into the archive"
    );
}

#[test]
fn links_view_serves_a_live_issue_neighborhood() {
    let vault = temp_vault("links-issue");
    let issue = issue_with_sections(&vault, "Tracked");
    write_doc(
        &vault,
        "docs/links-to-issue.md",
        &format!(
            "---\nid: NASK-llll00\ntype: doc\ntitle: Links To Issue\ncreated: \
             \"2026-08-20T10:00:00Z\"\nupdated: \"2026-08-20T10:00:00Z\"\n---\n\n# Links To \
             Issue\n\n[[{}]]\n",
            issue.id
        ),
    );

    let out = match read_view(
        &vault,
        &issue.id,
        ReadView::Links,
        &ReadViewOptions::default(),
    )
    .expect("links view")
    {
        nask_core::unified::ReadViewResult::Links(links) => links,
        other => panic!("links payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some(issue.id.as_str()));
    assert_eq!(out.title, "Tracked");
    // The doc links to the issue: the issue's backlinks carry it, and
    // the issue links nothing — identical values to the graph fns over
    // the same node path.
    let graph = nask_core::graph::build_vault_graph(&vault).expect("graph");
    let issue_path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    let path = issue_path
        .strip_prefix(&vault.root)
        .unwrap_or(&issue_path)
        .display()
        .to_string();
    assert_eq!(out.forward, graph.forward_links(&path));
    assert_eq!(out.backlinks, vec!["docs/links-to-issue.md"]);
    assert_eq!(out.backlinks, graph.backlinks(&path));
    assert!(!out.orphans, "the issue has an inbound link");
    assert_eq!(out.orphans, graph.is_orphan(&path));
    let live = nask_core::issue::read_issue(&vault, &issue.id).expect("re-read");
    assert_eq!(out.version, live.version());
}

#[test]
fn links_view_serves_an_archived_record_and_reports_its_real_orphan_status() {
    let vault = temp_vault("links-archived");
    let issue = issue_with_sections(&vault, "Tracked");
    let archived = archive_issue(&vault, issue);

    // The archived record links to a doc (an in-body markdown link) —
    // the node key is the archived pseudo-path.
    let mut record = nask_core::archive::read_archived(&vault, &archived)
        .expect("archive read")
        .expect("record present");
    record.body = "## Alpha\n\nSee [the doc](../docs/views.md).\n".to_string();
    nask_core::archive::write_archived(&vault, &record).expect("archive write");

    let out = match read_view(
        &vault,
        &archived,
        ReadView::Links,
        &ReadViewOptions::default(),
    )
    .expect("links view")
    {
        nask_core::unified::ReadViewResult::Links(links) => links,
        other => panic!("links payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some(archived.as_str()));
    assert_eq!(out.title, "Tracked");
    let graph = nask_core::graph::build_vault_graph(&vault).expect("graph");
    let node = nask_core::graph::archived_node_path(&vault, &archived);
    assert_eq!(out.forward, graph.forward_links(&node));
    assert_eq!(out.backlinks, graph.backlinks(&node));
    assert_eq!(out.dangling, graph.dangling_links(&node));
    // The archived node's orphan status is really computed (the
    // live-nodes-only search reported a blanket `false`).
    assert!(!out.orphans, "the archived record links out");
    assert_eq!(out.orphans, graph.is_orphan(&node));
    let record = nask_core::archive::read_archived(&vault, &archived)
        .expect("archive re-read")
        .expect("record present");
    assert_eq!(out.version, record.version());

    // The fix under test: an archived node with no links is a real
    // orphan (the live-nodes-only search reported a blanket `false` and
    // the view would have served a wrong status).
    let bare = archive_issue(&vault, issue_with_sections(&vault, "Bare"));
    let graph = nask_core::graph::build_vault_graph(&vault).expect("graph");
    assert!(
        graph.is_orphan(&nask_core::graph::archived_node_path(&vault, &bare)),
        "an archived node with no links is a real orphan"
    );
    // And a linkless live node still reports orphan (the live path is
    // unchanged by the fix).
    let live_bare = create_issue(&vault, "Live bare");
    let graph = nask_core::graph::build_vault_graph(&vault).expect("graph");
    let live_path =
        nask_core::issue::find_issue_path(&vault, &live_bare.id).expect("live issue path");
    let live_key = live_path
        .strip_prefix(&vault.root)
        .unwrap_or(&live_path)
        .display()
        .to_string();
    assert!(
        graph.is_orphan(&live_key),
        "a linkless live node is an orphan"
    );
}

#[test]
fn kind_limited_views_refuse_per_their_recorded_reason() {
    let vault = temp_vault("per-view-kinds");
    write_doc(&vault, "docs/views.md", &views_doc());
    let issue = create_issue(&vault, "Tracked");
    let archived = archive_an_issue(&vault, "Archived");
    write_doc(&vault, "notes/plain.md", "# Plain\n\ntext\n");

    // `toc` on live issues, archived records, and plain Markdown: the
    // boundary and its reason only — no alternatives menu.
    for target in [&issue.id, &archived, &"notes/plain.md".to_string()] {
        let error = read_view(&vault, target, ReadView::Toc, &ReadViewOptions::default())
            .expect_err("toc is doc-only");
        let message = error.to_string();
        assert!(
            message.contains("the toc view serves doc targets only")
                && message.contains("no auto-TOC subject"),
            "the toc refusal states the boundary and its reason: {message}"
        );
        assert!(
            !message.contains("`list`") && !message.contains("issue show"),
            "the toc refusal carries no alternatives menu: {message}"
        );
    }

    // `links` on plain Markdown: the refusal states the node space and
    // the view's served entity kinds.
    let error = read_view(
        &vault,
        "notes/plain.md",
        ReadView::Links,
        &ReadViewOptions::default(),
    )
    .expect_err("plain Markdown is outside the links view's served kinds");
    let message = error.to_string();
    assert!(
        message.contains("one node per Markdown file under docs/ and issues/")
            && message.contains("plain Markdown, is outside the served node kinds"),
        "the links refusal states the node space: {message}"
    );

    // `meta`: unchanged scope (doc and live issue), unchanged message.
    for (target, kind) in [
        (&archived, "ArchivedIssue"),
        (&"notes/plain.md".to_string(), "PlainMarkdown"),
    ] {
        let error = read_view(&vault, target, ReadView::Meta, &ReadViewOptions::default())
            .expect_err("meta is doc and live-issue scoped");
        let message = error.to_string();
        assert!(
            message.contains("the meta view serves doc and live issue targets")
                && message.contains(kind),
            "the meta refusal keeps its message: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// The registry walk: every view declares its served kinds (or is
// deliberately kind-blind), and the declaration IS the gate's source
// ---------------------------------------------------------------------------

#[test]
fn every_read_view_declares_its_served_kinds() {
    use nask_core::target::TargetKind;
    use nask_core::target::TargetKind::{ArchivedIssue, ImportedDoc, LiveIssue, PlainMarkdown};

    // The recorded matrix, per view: `Some(kinds)` for the kind-limited
    // views (wire order), `None` for the kind-blind ones.
    let expected: [(ReadView, Option<Vec<TargetKind>>); 15] = [
        (ReadView::Full, None),
        (ReadView::Map, None),
        (ReadView::Slice, None),
        (ReadView::Markdown, None),
        (ReadView::Version, None),
        (ReadView::Meta, Some(vec![ImportedDoc, LiveIssue])),
        (
            ReadView::Section,
            Some(vec![ImportedDoc, LiveIssue, ArchivedIssue, PlainMarkdown]),
        ),
        (
            ReadView::Table,
            Some(vec![ImportedDoc, LiveIssue, ArchivedIssue, PlainMarkdown]),
        ),
        (ReadView::Toc, Some(vec![ImportedDoc])),
        (
            ReadView::Links,
            Some(vec![ImportedDoc, LiveIssue, ArchivedIssue]),
        ),
        (ReadView::Integrity, None),
        (ReadView::Neighbors, None),
        (ReadView::Path, None),
        (ReadView::Overview, None),
        (ReadView::Commits, None),
    ];
    assert_eq!(
        ReadView::ALL.len(),
        expected.len(),
        "the registry walk covers every variant"
    );
    for (index, (view, wanted)) in expected.iter().enumerate() {
        assert_eq!(view, &ReadView::ALL[index], "the walk is in wire order");
        assert_eq!(
            view.served_kinds(),
            wanted.as_deref(),
            "the served-kind declaration for {}",
            view.wire_name()
        );
    }
}

// ---------------------------------------------------------------------------
// Per-view param misuse is loud, never silently ignored
// ---------------------------------------------------------------------------

/// One misuse case: the view, a field-mutating closure over the
/// default options, and the assertion label (kept on one line so the
/// case table stays readable).
fn misuse_case(
    view: ReadView,
    label: &'static str,
    set: impl FnOnce(&mut ReadViewOptions),
) -> (ReadView, ReadViewOptions, &'static str) {
    let mut options = ReadViewOptions::default();
    set(&mut options);
    (view, options, label)
}

#[test]
fn params_misuse_rejects_loudly_per_view() {
    let vault = temp_vault("params");
    write_doc(&vault, "docs/views.md", &views_doc());

    // `section`/`rows` belong to section/table; `range`/`all` to full.
    let sec = || vec!["Views".to_string(), "Alpha".to_string()];
    let misuses = vec![
        misuse_case(ReadView::Full, "full rejects section", |o| {
            o.section = sec();
        }),
        misuse_case(ReadView::Full, "full rejects rows", |o| {
            o.rows = Some((1, 2));
        }),
        misuse_case(ReadView::Meta, "meta rejects range", |o| {
            o.range = Some((1, 2));
        }),
        misuse_case(ReadView::Meta, "meta rejects all", |o| o.all = true),
        misuse_case(ReadView::Meta, "meta rejects section", |o| {
            o.section = sec();
        }),
        misuse_case(ReadView::Meta, "meta rejects rows", |o| {
            o.rows = Some((1, 2));
        }),
        misuse_case(ReadView::Section, "section rejects rows", |o| {
            o.rows = Some((1, 2));
        }),
        misuse_case(ReadView::Table, "table rejects all", |o| o.all = true),
        misuse_case(ReadView::Table, "table rejects range", |o| {
            o.range = Some((1, 2));
        }),
        misuse_case(ReadView::Toc, "toc rejects section", |o| o.section = sec()),
        misuse_case(ReadView::Toc, "toc rejects rows", |o| o.rows = Some((1, 2))),
        misuse_case(ReadView::Links, "links rejects section", |o| {
            o.section = sec();
        }),
        misuse_case(ReadView::Links, "links rejects rows", |o| {
            o.rows = Some((1, 2));
        }),
    ];
    for (view, options, label) in misuses {
        let error = read_view(&vault, "views", view, &options).expect_err(label);
        assert!(
            error.to_string().contains("does not apply to this view"),
            "{label}: the rejection names the view/param misuse: {error}"
        );
    }
}

/// Coverage note: the two guard-only combos without a direct test case
/// elsewhere (the guards are never silently ignored) get their own
/// cases here.
#[test]
fn params_misuse_rejects_rows_on_toc_and_links() {
    let vault = temp_vault("params-rows");
    write_doc(&vault, "docs/views.md", &views_doc());
    let rows = Some((1, 2));
    for (view, label) in [
        (ReadView::Toc, "toc rejects rows"),
        (ReadView::Links, "links rejects rows"),
    ] {
        let options = ReadViewOptions {
            rows,
            ..ReadViewOptions::default()
        };
        let error = read_view(&vault, "views", view, &options).expect_err(label);
        assert!(
            error.to_string().contains("does not apply to this view"),
            "{label}: the rejection names the view/param misuse: {error}"
        );
    }
}

/// `range`/`all` are full-view-only parameters — the doc views must not
/// accept them SILENTLY, or the "never a silent ignore" contract is
/// contradicted. Each accepting arm rejects both, loudly.
#[test]
fn params_misuse_rejects_stale_full_view_args_on_doc_views() {
    let vault = temp_vault("params-sweep");
    write_doc(&vault, "docs/views.md", &views_doc());

    let misuses: Vec<(ReadView, ReadViewOptions, &str)> = vec![
        (
            ReadView::Section,
            ReadViewOptions {
                section: vec!["Views".to_string(), "Alpha".to_string()],
                range: Some((1, 2)),
                ..ReadViewOptions::default()
            },
            "section rejects range",
        ),
        (
            ReadView::Section,
            ReadViewOptions {
                section: vec!["Views".to_string(), "Alpha".to_string()],
                all: true,
                ..ReadViewOptions::default()
            },
            "section rejects all",
        ),
        (
            ReadView::Table,
            ReadViewOptions {
                section: vec!["Views".to_string(), "Data".to_string()],
                range: Some((1, 2)),
                ..ReadViewOptions::default()
            },
            "table rejects range",
        ),
        (
            ReadView::Toc,
            ReadViewOptions {
                range: Some((1, 2)),
                ..ReadViewOptions::default()
            },
            "toc rejects range",
        ),
        (
            ReadView::Toc,
            ReadViewOptions {
                all: true,
                ..ReadViewOptions::default()
            },
            "toc rejects all",
        ),
        (
            ReadView::Links,
            ReadViewOptions {
                range: Some((1, 2)),
                ..ReadViewOptions::default()
            },
            "links rejects range",
        ),
        (
            ReadView::Links,
            ReadViewOptions {
                all: true,
                ..ReadViewOptions::default()
            },
            "links rejects all",
        ),
    ];
    for (view, options, label) in misuses {
        let error = read_view(&vault, "views", view, &options).expect_err(label);
        assert!(
            error.to_string().contains("does not apply to this view"),
            "{label}: the rejection names the view/param misuse: {error}"
        );
    }
}

/// One traversal-parameter mutator for the misuse matrix below.
type TraversalMutator = fn(&mut ReadViewOptions);

/// The traversal quartet (`depth`/`edge`/`direction`/`to`) belongs to
/// `neighbors`/`path`; every other view rejects it loudly like every
/// other wrong-view parameter — never a silent ignore.
#[test]
fn params_misuse_rejects_traversal_quartet_on_non_traversal_views() {
    let vault = temp_vault("params-traversal");
    write_doc(&vault, "docs/views.md", &views_doc());

    // Base options that render each view successfully, so a failure can
    // only come from the injected traversal parameter.
    let valid_base = |view: ReadView| -> ReadViewOptions {
        let mut options = ReadViewOptions::default();
        match view {
            ReadView::Slice => options.range = Some((1, 2)),
            ReadView::Section => options.section = vec!["Views".to_string()],
            ReadView::Table => options.section = vec!["Data".to_string()],
            _ => {}
        }
        options
    };
    let mutators: [(&str, TraversalMutator); 4] = [
        ("depth", |o| o.depth = Some(2)),
        ("edge", |o| o.edge = Some("wikilink".to_string())),
        ("direction", |o| o.direction = Some("in".to_string())),
        ("to", |o| o.to = Some("views".to_string())),
    ];
    for view in [
        ReadView::Full,
        ReadView::Map,
        ReadView::Slice,
        ReadView::Meta,
        ReadView::Section,
        ReadView::Table,
        ReadView::Toc,
        ReadView::Links,
    ] {
        for (param, set) in mutators {
            let mut options = valid_base(view);
            set(&mut options);
            let label = format!("{view} rejects `{param}`");
            let error = read_view(&vault, "views", view, &options).expect_err(&label);
            assert!(
                error.to_string().contains("does not apply to this view"),
                "{label}: {error}"
            );
        }
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// map-first read ordering + targeted-slice mode
// ---------------------------------------------------------------------------

fn full_map(vault: &Vault, target: &str) -> Vec<nask_core::unified::SectionMapEntry> {
    match read_view(vault, target, ReadView::Full, &ReadViewOptions::default()).expect("full view")
    {
        ReadViewResult::Full(numbered) => numbered.map,
        other => panic!("expected full view, got {other:?}"),
    }
}

#[test]
fn full_read_leads_with_the_canonical_section_map() {
    let vault = temp_vault("map-full");
    write_doc(&vault, "docs/views.md", &views_doc());

    let map = full_map(&vault, "views");
    let paths: Vec<_> = map.iter().map(|entry| entry.path.join("/")).collect();
    assert_eq!(
        paths,
        vec![
            "Views",
            "Views/Alpha",
            "Views/Alpha/Nested",
            "Views/Data",
            "Views/References"
        ],
        "the map lists every section in document order with full-ancestry paths"
    );
    assert_eq!(
        map.iter().map(|entry| entry.level).collect::<Vec<_>>(),
        vec![1, 2, 3, 2, 2],
        "levels mirror the heading depths"
    );
    // Ranges are ordered and cover the section spans in full-document
    // coordinates.
    for pair in map.windows(2) {
        assert!(
            pair[0].start_line < pair[1].start_line,
            "map must be ordered"
        );
    }
    assert_eq!(map[0].path, vec!["Views"]);
    assert!(map[0].start_line < map[1].start_line);

    // Per-section link inventory: the References section references
    // [[NASK-ssss00]]; sections without links carry none. External
    // URLs are not vault references and never appear.
    let references = map
        .iter()
        .find(|entry| entry.path == ["Views", "References"])
        .unwrap();
    assert_eq!(references.links, vec!["NASK-ssss00".to_string()]);
    let alpha = map
        .iter()
        .find(|entry| entry.path == ["Views", "Alpha"])
        .unwrap();
    assert_eq!(alpha.links, [] as [std::string::String; 0]);

    let full = read_view(
        &vault,
        "views",
        ReadView::Full,
        &ReadViewOptions {
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("full wire view");
    let json = serde_json::to_value(&full).expect("full view serializes");
    let wire_map = json["map"]
        .as_array()
        .unwrap_or_else(|| panic!("wire map: {json}"));
    let references_wire = wire_map
        .iter()
        .find(|entry| entry["path"] == serde_json::json!(["Views", "References"]))
        .expect("References wire entry");
    assert_eq!(
        references_wire["links"],
        serde_json::json!(["NASK-ssss00"]),
        "non-empty links ride the map wire: {references_wire}"
    );
    let alpha_wire = wire_map
        .iter()
        .find(|entry| entry["path"] == serde_json::json!(["Views", "Alpha"]))
        .expect("Alpha wire entry");
    assert!(
        alpha_wire.get("links").is_none(),
        "empty links are omitted: {alpha_wire}"
    );
    assert!(
        wire_map
            .iter()
            .all(|entry| entry.get("protected").is_none()),
        "false protected is omitted: {wire_map:?}"
    );

    // No body lines in the map itself (bounded structure).
    assert!(map.iter().all(|entry| entry.start_line >= 1));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn full_read_marks_protected_sections_in_the_map() {
    let vault = temp_vault("map-protected");
    let issue = create_issue(&vault, "Tracked");
    write_doc(&vault, "docs/views.md", &views_doc());

    // The issue's managed History section is protected in the map.
    let map = full_map(&vault, &issue.id);
    let history = map
        .iter()
        .find(|entry| entry.path == ["History"])
        .unwrap_or_else(|| panic!("issue map must carry History: {map:?}"));
    assert!(
        history.protected,
        "the managed History section is protected"
    );

    let issue_full = read_view(
        &vault,
        &issue.id,
        ReadView::Full,
        &ReadViewOptions {
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("issue full wire view");
    let issue_json = serde_json::to_value(&issue_full).expect("issue full serializes");
    let history_wire = issue_json["map"]
        .as_array()
        .unwrap_or_else(|| panic!("issue wire map: {issue_json}"))
        .iter()
        .find(|entry| entry["path"] == serde_json::json!(["History"]))
        .expect("History wire entry");
    assert_eq!(
        history_wire["protected"], true,
        "protected rides the map wire when true: {history_wire}"
    );

    // A plain doc has no managed sections — nothing is protected.
    let doc_map = full_map(&vault, "views");
    assert!(
        doc_map.iter().all(|entry| !entry.protected),
        "a plain doc marks no section protected: {doc_map:?}"
    );
    let doc_full = read_view(
        &vault,
        "views",
        ReadView::Full,
        &ReadViewOptions {
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("doc full wire view");
    let doc_json = serde_json::to_value(&doc_full).expect("doc full serializes");
    assert!(
        doc_json["map"]
            .as_array()
            .expect("doc wire map")
            .iter()
            .all(|entry| entry.get("protected").is_none()),
        "false protected is omitted on the wire: {doc_json}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn map_view_returns_bounded_structure_only() {
    let vault = temp_vault("map-view");
    write_doc(&vault, "docs/views.md", &views_doc());

    let out =
        read_view(&vault, "views", ReadView::Map, &ReadViewOptions::default()).expect("map view");
    let json = match &out {
        ReadViewResult::Map(map) => serde_json::to_value(map).unwrap(),
        other => panic!("expected map view, got {other:?}"),
    };
    let full_map_value = serde_json::to_value(full_map(&vault, "views")).unwrap();
    assert_eq!(
        json["map"], full_map_value,
        "map view matches the full view's map"
    );
    assert!(
        json["version"].as_str().is_some(),
        "the map carries the version token"
    );
    assert!(
        json.get("lines").is_none(),
        "the map view is bounded structure — no body lines: {json}"
    );

    // Misuse: map takes no slice selectors.
    for mutate in [
        |options: &mut ReadViewOptions| options.range = Some((1, 2)),
        |options: &mut ReadViewOptions| options.section = vec!["Alpha".to_string()],
        |options: &mut ReadViewOptions| options.all = true,
        |options: &mut ReadViewOptions| options.rows = Some((1, 2)),
    ] {
        let mut options = ReadViewOptions::default();
        mutate(&mut options);
        let error = read_view(&vault, "views", ReadView::Map, &options)
            .expect_err("map misuse must be loud");
        assert!(
            error.to_string().contains("map"),
            "the error must name the view: {error}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slice_view_by_section_returns_map_plus_targeted_lines() {
    let vault = temp_vault("slice-section");
    write_doc(&vault, "docs/views.md", &views_doc());

    let options = ReadViewOptions {
        section: vec!["Views".to_string(), "Data".to_string()],
        ..ReadViewOptions::default()
    };
    // The slice comes FIRST: after a full read of the same doc it would
    // be covered by the head and serve the unchanged stub.
    let out = match read_view(&vault, "views", ReadView::Slice, &options).expect("slice view") {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    let map = full_map(&vault, "views");
    assert_eq!(
        serde_json::to_value(&out.map).unwrap(),
        serde_json::to_value(&map).unwrap(),
        "the slice carries the canonical map"
    );
    let data = map
        .iter()
        .find(|entry| entry.path == ["Views", "Data"])
        .unwrap();
    let numbers: Vec<_> = out.lines.iter().map(|line| line.number).collect();
    assert_eq!(
        numbers,
        (data.start_line..=data.end_line).collect::<Vec<_>>(),
        "the slice covers exactly the section's full-document lines"
    );
    assert!(
        out.lines
            .iter()
            .any(|line| line.text.contains("| Name | Qty |"))
    );
    assert_eq!(out.version, read_version(&vault, "views"));
    fs::remove_dir_all(&vault.root).ok();
}

fn read_version(vault: &Vault, target: &str) -> String {
    let unified = read(
        vault,
        target,
        nask_core::unified::UnifiedReadOptions::default(),
    )
    .expect("read");
    unified.read.version
}

#[test]
fn slice_view_by_range_returns_map_plus_range_lines() {
    let vault = temp_vault("slice-range");
    write_doc(&vault, "docs/views.md", &views_doc());

    // A body range (frontmatter lines are hidden from the default
    // surface — a hidden zone slices empty, the full view's existing
    // contract).
    let options = ReadViewOptions {
        range: Some((9, 11)),
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "views", ReadView::Slice, &options).expect("slice view") {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    let numbers: Vec<_> = out.lines.iter().map(|line| line.number).collect();
    assert_eq!(numbers, vec![9, 10, 11]);

    // Bounds are loud with the document's line count.
    let over = ReadViewOptions {
        range: Some((1, 100_000)),
        ..ReadViewOptions::default()
    };
    let error = read_view(&vault, "views", ReadView::Slice, &over)
        .expect_err("out-of-bounds slice must be loud");
    let message = error.to_string();
    assert!(message.contains("out of bounds"), "{message}");
    assert!(message.contains("lines"), "{message}");

    let degenerate = ReadViewOptions {
        range: Some((0, 2)),
        ..ReadViewOptions::default()
    };
    let error = read_view(&vault, "views", ReadView::Slice, &degenerate)
        .expect_err("degenerate range must be loud");
    assert!(error.to_string().contains("1-based"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

/// The slice payload must apply the same numbered-line wire contract as
/// the full view: `terminator` rides only when it is not `"\n"`
/// (absent = LF), `section` only on a change (absent = carry forward;
/// explicit `null` = no section; the first emitted line always carries
/// its value), `protected` only when true, and `number` always. Both
/// numbered surfaces reconstruct byte-exact text as
/// `text + (terminator ?? "\n")`.
#[test]
fn slice_view_wire_applies_the_line_contract() {
    let vault = temp_vault("slice-wire");
    write_doc(&vault, "docs/views.md", &views_doc());

    // A section slice whose span crosses a section change (Views >
    // Alpha, then the nested section) — the emit-on-change rule plus
    // carry-forward must round-trip the Rust-side section values.
    let options = ReadViewOptions {
        section: vec!["Alpha".to_string()],
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "views", ReadView::Slice, &options).expect("slice view") {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    let json = serde_json::to_value(&out).expect("the slice serializes");
    let wire = json["lines"].as_array().expect("lines array").clone();
    assert_eq!(
        wire.len(),
        out.lines.len(),
        "every slice line is on the wire"
    );
    assert!(wire.len() > 1, "the fixture slice spans several lines");

    // `number` always rides, in full-document coordinates.
    for (index, line) in wire.iter().enumerate() {
        assert_eq!(
            line["number"],
            serde_json::json!(out.lines[index].number),
            "{line}"
        );
    }

    // LF terminators stay off the wire (the fixture is LF-only).
    for line in &wire {
        assert!(line.get("terminator").is_none(), "LF stays off: {line}");
    }

    // `section`: first line carries its value; changes emit; absent
    // means carry forward — reconstructed, it equals the Rust values.
    let mut section_changed = false;
    let mut current: Option<String> = None;
    for (index, line) in wire.iter().enumerate() {
        match line.get("section") {
            None => {} // carried forward
            Some(serde_json::Value::Null) => current = None,
            Some(serde_json::Value::String(path)) => current = Some(path.clone()),
            Some(other) => panic!("bad section emission: {other}"),
        }
        if index == 0 {
            assert!(
                line.get("section").is_some(),
                "the first emitted line always carries its section: {line}"
            );
        } else if line.get("section").is_some() {
            section_changed = true;
        }
        assert_eq!(current, out.lines[index].section, "line {index}: {line}");
    }
    assert!(
        section_changed,
        "a section change emits its value: {wire:?}"
    );

    // `protected` only when true: a frontmatter-range slice emits the
    // fences flagged and leaves body lines without the key; the first
    // emitted line carries an explicit `null` section (outside any
    // heading section).
    let options = ReadViewOptions {
        range: Some((1, 10)),
        ..ReadViewOptions::default()
    };
    let out = match read_view(&vault, "views", ReadView::Slice, &options).expect("range slice") {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    let json = serde_json::to_value(&out).expect("the slice serializes");
    let wire = json["lines"].as_array().expect("lines array").clone();
    assert_eq!(
        wire.first().map(|line| line["section"].clone()),
        Some(serde_json::Value::Null),
        "a first line outside any section emits explicit null: {wire:?}"
    );
    for (index, line) in wire.iter().enumerate() {
        assert!(line.get("terminator").is_none(), "LF stays off: {line}");
        if out.lines[index].protected {
            assert_eq!(line["protected"], true, "protected rides when true: {line}");
        } else {
            assert!(
                line.get("protected").is_none(),
                "unprotected lines omit the flag: {line}"
            );
        }
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slice_view_section_errors_are_loud_with_context() {
    let vault = temp_vault("slice-errors");
    write_doc(&vault, "docs/views.md", &views_doc());

    // Unknown heading: the error names the top-level headings found.
    let options = ReadViewOptions {
        section: vec!["Nope".to_string()],
        ..ReadViewOptions::default()
    };
    let error = read_view(&vault, "views", ReadView::Slice, &options)
        .expect_err("unknown section must be loud");
    let message = error.to_string();
    assert!(message.contains("Nope"), "{message}");
    assert!(
        message.contains("Views"),
        "the error lists found headings: {message}"
    );
    assert!(
        message.contains("lines"),
        "the error carries line context: {message}"
    );

    // Ambiguous sibling duplicates: both candidates named with ranges.
    // The selector is a full map path (exact, no tolerant matching).
    let ambiguous = "---\nid: NASK-aaaa00\ntype: doc\ntitle: Dup\n---\n\n# Dup\n\n## Same\n\nfirst\n\n## Other\n\nmiddle\n\n## Same\n\nsecond\n".to_string();
    write_doc(&vault, "docs/dup.md", &ambiguous);
    let options = ReadViewOptions {
        section: vec!["Dup".to_string(), "Same".to_string()],
        ..ReadViewOptions::default()
    };
    let error = read_view(&vault, "dup", ReadView::Slice, &options)
        .expect_err("ambiguous section must be loud");
    let message = error.to_string();
    assert!(message.to_lowercase().contains("ambiguous"), "{message}");
    assert!(message.contains("line"), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slice_view_requires_exactly_one_selector() {
    let vault = temp_vault("slice-misuse");
    write_doc(&vault, "docs/views.md", &views_doc());

    let neither = ReadViewOptions::default();
    let error = read_view(&vault, "views", ReadView::Slice, &neither)
        .expect_err("slice without a selector must be loud");
    assert!(error.to_string().contains("slice"), "{error}");

    let both = ReadViewOptions {
        range: Some((1, 2)),
        section: vec!["Data".to_string()],
        ..ReadViewOptions::default()
    };
    let error = read_view(&vault, "views", ReadView::Slice, &both)
        .expect_err("slice with two selectors must be loud");
    assert!(error.to_string().contains("slice"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

/// `slice` is `full`'s bounded cousin — it accepts `all` exactly like
/// `full` (revealing the hidden managed lines in the sliced span), while
/// slicing without `all` keeps masking them and the other wrong-view
/// parameters still reject loudly.
#[test]
fn slice_accepts_all_and_reveals_protected_content() {
    let vault = temp_vault("slice-all");
    write_doc(
        &vault,
        "docs/sliced.md",
        "---\nid: NASK-slice0\ntype: doc\ntitle: Sliced\ncreated: now\nupdated: now\n---\n\n# Sliced\n\n## Body\n\nvisible\n\n## History\n\n- 2026-08-01T10:00:00Z created\n",
    );

    // Default: the managed History tail is masked from the slice lines.
    let masked = read_view(
        &vault,
        "sliced",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Sliced".to_string()],
            ..ReadViewOptions::default()
        },
    )
    .expect("slice read");
    let ReadViewResult::Slice(masked) = &masked else {
        panic!("expected the slice payload: {masked:?}");
    };
    assert!(
        !masked
            .lines
            .iter()
            .any(|line| line.text.starts_with("- 2026-08-01T10:00:00Z")),
        "the managed History tail stays masked by default: {:?}",
        masked.lines
    );

    // `all: true` reveals the managed lines inside the sliced span.
    let revealed = read_view(
        &vault,
        "sliced",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Sliced".to_string()],
            all: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("slice read with all");
    let ReadViewResult::Slice(revealed) = &revealed else {
        panic!("expected the slice payload: {revealed:?}");
    };
    let history_entry = revealed
        .lines
        .iter()
        .find(|line| line.text.starts_with("- 2026-08-01T10:00:00Z"))
        .unwrap_or_else(|| {
            panic!(
                "all reveals the managed History entry: {:?}",
                revealed.lines
            )
        });
    assert!(history_entry.protected, "the revealed line is protected");

    // The other wrong-view parameters still reject on `slice`.
    let rows = ReadViewOptions {
        section: vec!["Sliced".to_string()],
        rows: Some((1, 2)),
        ..ReadViewOptions::default()
    };
    let error =
        read_view(&vault, "sliced", ReadView::Slice, &rows).expect_err("slice rejects rows");
    assert!(
        error.to_string().contains("does not apply to this view"),
        "{error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_section_map_is_deterministic_across_reads() {
    let vault = temp_vault("map-deterministic");
    write_doc(&vault, "docs/views.md", &views_doc());

    // The map renders deterministically (document order, bounds, links).
    // The repeat-read identity is pinned by
    // `the_repeat_read_serves_the_identical_version_token` below — a
    // second full read of the same target serves the typed stub.
    let first = full_map(&vault, "views");
    assert!(!first.is_empty(), "the map renders the fixture sections");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_repeat_read_serves_the_identical_version_token() {
    // The repeat read stubs with the identical version token, pinning
    // hash-keyed identity (not mtime guesses).
    let vault = temp_vault("map-deterministic-stub");
    write_doc(&vault, "docs/views.md", &views_doc());
    let first = read_view(&vault, "views", ReadView::Full, &ReadViewOptions::default())
        .expect("first view");
    let nask_core::unified::ReadViewResult::Full(first_read) = &first else {
        panic!("the first read is full: {first:?}");
    };
    let first_version = first_read.version.clone();
    let second = read_view(&vault, "views", ReadView::Full, &ReadViewOptions::default())
        .expect("repeat view");
    let nask_core::unified::ReadViewResult::FileUnchanged(stub) = second else {
        panic!("the repeat read must stub: {second:?}");
    };
    assert_eq!(stub.version, first_version);
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 1);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// integrity view: the document-level link-integrity report
// ---------------------------------------------------------------------------

#[test]
fn integrity_view_reports_document_level_link_integrity() {
    let vault = temp_vault("integrity-doc");
    write_doc(
        &vault,
        "docs/a.md",
        "---\nid: NASK-intg00\n---\n\n# Integrity\n\n[[a]] and [[no-such]] and [ok](./b.md) \
and [root](docs/b.md) and [ext](https://x.io)\n",
    );
    write_doc(&vault, "docs/b.md", "# B\n");
    let view = read_view(
        &vault,
        "docs/a.md",
        ReadView::Integrity,
        &ReadViewOptions::default(),
    )
    .expect("integrity view");
    let nask_core::unified::ReadViewResult::Integrity(result) = view else {
        panic!("expected the integrity payload, got {view:?}");
    };
    assert_eq!(result.id.as_deref(), Some("NASK-intg00"));
    assert_eq!(result.title, "Integrity");
    assert!(result.version.starts_with("sha256:"), "{}", result.version);
    // The report is scoped to the target file: every entry cites it.
    assert!(
        result
            .entries
            .iter()
            .all(|entry| entry.source == "docs/a.md")
    );
    // Five links written: one per class minus the external url (never
    // classified) — the canonical relative form resolves, the vault-root
    // form does not (strict source-relative resolution).
    let summary = result.summary;
    assert_eq!(summary.total, 4);
    assert_eq!(summary.self_links, 1);
    assert_eq!(summary.unresolved, 2);
    assert_eq!(summary.resolved, 1);
    assert_eq!(summary.trash, 0);
    assert_eq!(summary.archived, 0);
    assert!(!result.truncated);
    // Location + type + resolution per entry.
    let self_entry = result
        .entries
        .iter()
        .find(|entry| entry.target == "a")
        .expect("self entry");
    assert_eq!(self_entry.kind, "wikilink");
    assert_eq!(
        self_entry.status,
        nask_core::graph::LinkIntegrityStatus::SelfLink
    );
    assert_eq!(self_entry.line, 7);
    assert_eq!(self_entry.column, 1);
    let ok_entry = result
        .entries
        .iter()
        .find(|entry| entry.target == "./b.md")
        .expect("resolved entry");
    assert_eq!(ok_entry.kind, "markdown_link");
    assert_eq!(
        ok_entry.status,
        nask_core::graph::LinkIntegrityStatus::Resolved
    );
    assert_eq!(ok_entry.resolved_to.as_deref(), Some("docs/b.md"));
    let root_entry = result
        .entries
        .iter()
        .find(|entry| entry.target == "docs/b.md")
        .expect("vault-root entry");
    assert_eq!(
        root_entry.status,
        nask_core::graph::LinkIntegrityStatus::Unresolved,
        "the vault-root form does not resolve relative to its source file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn integrity_view_serves_issue_and_plain_targets() {
    let vault = temp_vault("integrity-kinds");
    let issue = create_issue(&vault, "Integrity issue");
    let view = read_view(
        &vault,
        &issue.id,
        ReadView::Integrity,
        &ReadViewOptions::default(),
    )
    .expect("issue integrity view");
    let nask_core::unified::ReadViewResult::Integrity(result) = view else {
        panic!("expected the integrity payload, got {view:?}");
    };
    assert_eq!(result.id.as_deref(), Some(issue.id.as_str()));
    assert_eq!(
        result.summary.total, 0,
        "an empty issue body carries no links"
    );

    // A plain Markdown target: no frontmatter id, integrity still reads it.
    write_doc(&vault, "docs/plain.md", "# Plain\n\n[[no-such-plain]]\n");
    let view = read_view(
        &vault,
        "docs/plain.md",
        ReadView::Integrity,
        &ReadViewOptions::default(),
    )
    .expect("plain integrity view");
    let nask_core::unified::ReadViewResult::Integrity(result) = view else {
        panic!("expected the integrity payload, got {view:?}");
    };
    assert_eq!(result.id, None);
    assert_eq!(result.title, "Plain");
    assert_eq!(result.summary.total, 1);
    assert_eq!(result.summary.unresolved, 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn integrity_view_rejects_archived_targets_loudly() {
    let vault = temp_vault("integrity-archived");
    let archived_id = archive_an_issue(&vault, "Archived read target");
    let error = read_view(
        &vault,
        &archived_id,
        ReadView::Integrity,
        &ReadViewOptions::default(),
    )
    .expect_err("archived targets reject");
    let message = error.to_string();
    assert!(
        message.contains("integrity") && message.contains("archived"),
        "the rejection names the view and the reason: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn integrity_view_parameters_reject_misuse_loudly() {
    let vault = temp_vault("integrity-params");
    write_doc(&vault, "docs/a.md", "# A\n");
    for options in [
        ReadViewOptions {
            range: Some((1, 2)),
            ..ReadViewOptions::default()
        },
        ReadViewOptions {
            all: true,
            ..ReadViewOptions::default()
        },
        ReadViewOptions {
            section: vec!["Alpha".to_string()],
            ..ReadViewOptions::default()
        },
        ReadViewOptions {
            rows: Some((1, 2)),
            ..ReadViewOptions::default()
        },
    ] {
        // Overwrite the view name in errors via the returned type.
        let error = read_view(&vault, "docs/a.md", ReadView::Integrity, &options)
            .expect_err("parameters are not part of the integrity view");
        let message = error.to_string();
        assert!(
            message.contains("integrity") && message.contains("does not apply"),
            "loud misuse: {message}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// neighbors + path views: typed N-hop traversal
// ---------------------------------------------------------------------------

#[test]
fn neighbors_view_serves_any_target_with_filters() {
    let vault = temp_vault("neighbors");
    write_doc(&vault, "docs/a.md", "---\ntitle: A\n---\n\n# A\n\n[[b]]\n");
    write_doc(
        &vault,
        "docs/b.md",
        "---\ntitle: B\n---\n\n# B\n\n[c](docs/c.md)\n",
    );
    write_doc(&vault, "docs/c.md", "---\ntitle: C\n---\n\n# C\n");
    let view = read_view(
        &vault,
        "docs/a.md",
        ReadView::Neighbors,
        &ReadViewOptions {
            depth: Some(2),
            ..ReadViewOptions::default()
        },
    )
    .expect("neighbors view");
    let nask_core::unified::ReadViewResult::Neighbors(result) = view else {
        panic!("expected the neighbors payload, got {view:?}");
    };
    // The service echoes the served parameters.
    assert_eq!(result.depth, 2);
    assert_eq!(result.edge, "all");
    assert_eq!(result.direction, "both");
    assert_eq!(result.node.path, "docs/a.md");
    let paths: Vec<String> = result
        .neighbors
        .iter()
        .map(|hit| (hit.depth, hit.node.path.clone()))
        .map(|(_, path)| path)
        .collect();
    assert!(paths.contains(&"docs/b.md".to_string()));
    assert!(paths.contains(&"docs/c.md".to_string()));
    let hit_b = result
        .neighbors
        .iter()
        .find(|hit| hit.node.path == "docs/b.md")
        .expect("b hit");
    assert_eq!(hit_b.edge, "wikilink");
    assert_eq!(hit_b.depth, 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_view_serves_issue_ids_and_empty_results() {
    let vault = temp_vault("neighbors-issue");
    let issue = create_issue(&vault, "Isolated issue");
    let view = read_view(
        &vault,
        &issue.id,
        ReadView::Neighbors,
        &ReadViewOptions::default(),
    )
    .expect("issue neighbors view");
    let nask_core::unified::ReadViewResult::Neighbors(result) = view else {
        panic!("expected the neighbors payload, got {view:?}");
    };
    assert_eq!(result.node.kind, "issue");
    assert_eq!(result.node.id.as_deref(), Some(issue.id.as_str()));
    assert_eq!(result.neighbors, [] as [nask_core::graph::TraversalHit; 0]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_view_rejects_bad_filters_and_unknown_targets_loudly() {
    let vault = temp_vault("neighbors-bad");
    write_doc(&vault, "docs/a.md", "# A\n");
    // Unknown edge filter.
    let error = read_view(
        &vault,
        "docs/a.md",
        ReadView::Neighbors,
        &ReadViewOptions {
            edge: Some("sympathy".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect_err("unknown edge filter");
    assert!(error.to_string().contains("edge"), "{error}");
    // Unknown direction.
    let error = read_view(
        &vault,
        "docs/a.md",
        ReadView::Neighbors,
        &ReadViewOptions {
            direction: Some("sideways".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect_err("unknown direction");
    assert!(error.to_string().contains("direction"), "{error}");
    // Depth beyond the cap.
    let error = read_view(
        &vault,
        "docs/a.md",
        ReadView::Neighbors,
        &ReadViewOptions {
            depth: Some(4),
            ..ReadViewOptions::default()
        },
    )
    .expect_err("depth cap");
    assert!(error.to_string().contains("depth"), "{error}");
    // Unknown target.
    let error = read_view(
        &vault,
        "docs/ghost.md",
        ReadView::Neighbors,
        &ReadViewOptions::default(),
    )
    .expect_err("unknown root");
    assert!(error.to_string().contains("ghost"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn path_view_returns_the_chain_and_loud_no_path() {
    let vault = temp_vault("path");
    write_doc(&vault, "docs/a.md", "---\ntitle: A\n---\n\n# A\n\n[[b]]\n");
    write_doc(
        &vault,
        "docs/b.md",
        "---\ntitle: B\n---\n\n# B\n\n[c](docs/c.md)\n",
    );
    write_doc(&vault, "docs/c.md", "---\ntitle: C\n---\n\n# C\n");
    write_doc(&vault, "docs/iso.md", "---\ntitle: Iso\n---\n\n# Iso\n");
    let view = read_view(
        &vault,
        "docs/a.md",
        ReadView::Path,
        &ReadViewOptions {
            to: Some("docs/c.md".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect("path view");
    let nask_core::unified::ReadViewResult::Path(result) = view else {
        panic!("expected the path payload, got {view:?}");
    };
    assert!(result.found);
    assert_eq!(result.length, 2);
    assert_eq!(result.edge, "all");
    assert_eq!(result.nodes.len(), 3);
    assert_eq!(result.edges, vec!["wikilink", "wikilink"]);

    // No path is a loud typed result, never an error.
    let view = read_view(
        &vault,
        "docs/iso.md",
        ReadView::Path,
        &ReadViewOptions {
            to: Some("docs/a.md".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect("no-path is still a view result");
    let nask_core::unified::ReadViewResult::Path(result) = view else {
        panic!("expected the path payload");
    };
    assert!(!result.found);
    assert!(result.note.is_some());

    // A missing `to` endpoint rejects loudly.
    let error = read_view(
        &vault,
        "docs/a.md",
        ReadView::Path,
        &ReadViewOptions::default(),
    )
    .expect_err("the path view needs `to`");
    assert!(error.to_string().contains("to"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Read cache with file_unchanged stubs
// ---------------------------------------------------------------------------

use nask_core::unified::ReadViewResult;

/// The body of a doc with distinct ranges (one line per index).
fn body_doc(lines: usize) -> String {
    let mut text = String::from("---\nid: NASK-cache00\ntitle: Cached\n---\n\n# Cache\n\n");
    for index in 1..=lines {
        let _ = writeln!(text, "line {index}");
    }
    text
}

#[test]
fn repeated_read_of_the_same_version_returns_the_typed_stub() {
    let vault = temp_vault("cache-hit");
    write_doc(&vault, "docs/a.md", &body_doc(5));
    let options = ReadViewOptions::default();
    let first = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("first read");
    let ReadViewResult::Full(first_read) = &first else {
        panic!("first read is full: {first:?}");
    };
    let first_version = first_read.version.clone();

    let second = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("second read");
    let ReadViewResult::FileUnchanged(stub) = &second else {
        panic!("the repeated read must serve the typed stub: {second:?}");
    };
    assert!(stub.unchanged);
    assert_eq!(stub.version, first_version, "same content hash");
    assert_eq!(stub.previous_range, Some((1, 12)));
    assert_eq!(stub.title, "Cached");
    assert_eq!(
        nask_core::unified::read_cache_hits(&vault.root),
        1,
        "the hit counter observes exactly one stub"
    );

    // A narrower slice within the served span is also a stub.
    let slice = read_view(
        &vault,
        "docs/a.md",
        ReadView::Slice,
        &ReadViewOptions {
            range: Some((7, 9)),
            ..ReadViewOptions::default()
        },
    )
    .expect("narrow slice");
    let ReadViewResult::FileUnchanged(narrow) = &slice else {
        panic!("a covered slice hits the cache: {slice:?}");
    };
    assert_eq!(narrow.previous_range, Some((1, 12)));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn changed_version_reemits_and_rekeys_the_cache() {
    let vault = temp_vault("cache-invalidate");
    write_doc(&vault, "docs/a.md", &body_doc(5));
    let options = ReadViewOptions::default();
    let _ = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("prime");
    write_doc(&vault, "docs/a.md", &body_doc(7));
    let second = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("re-read");
    let ReadViewResult::Full(read) = &second else {
        panic!("a changed version re-emits: {second:?}");
    };
    assert_eq!(read.total_lines, 14, "the fresh body re-emits");
    // And the new version is now the cache head: another read stubs again.
    let third = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("third");
    let ReadViewResult::FileUnchanged(stub) = &third else {
        panic!("the refreshed head stubs: {third:?}");
    };
    assert_eq!(stub.previous_range, Some((1, 14)));
    fs::remove_dir_all(&vault.root).ok();
}

/// `refresh: true` is the documented escape from the
/// `file_unchanged` stub — the body is served even when the session
/// already received the same version/span. `refresh` belongs to the
/// body-emitting views only; every other view rejects it loudly.
#[test]
fn refresh_read_bypasses_the_unchanged_stub() {
    let vault = temp_vault("cache-refresh");
    write_doc(&vault, "docs/a.md", &body_doc(5));
    let options = ReadViewOptions::default();
    let first = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("first read");
    let ReadViewResult::Full(first_read) = &first else {
        panic!("first read is full: {first:?}");
    };
    assert_eq!(first_read.total_lines, 12);

    let second = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("second read");
    assert!(
        matches!(second, ReadViewResult::FileUnchanged(_)),
        "the repeat stubs: {second:?}"
    );

    let refreshed = read_view(
        &vault,
        "docs/a.md",
        ReadView::Full,
        &ReadViewOptions {
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("refresh read");
    let ReadViewResult::Full(read) = &refreshed else {
        panic!("refresh serves the body, never the stub: {refreshed:?}");
    };
    assert_eq!(read.total_lines, 12);
    assert_eq!(
        nask_core::unified::read_cache_hits(&vault.root),
        1,
        "the bypass itself is not a stub hit"
    );

    // The bypass re-keys the head; a plain repeat stubs again.
    let fourth = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("fourth");
    assert!(
        matches!(fourth, ReadViewResult::FileUnchanged(_)),
        "the refreshed head stubs: {fourth:?}"
    );
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 2);

    // The stub-immune views reject `refresh` (one misuse doctrine).
    let misuse = read_view(
        &vault,
        "docs/a.md",
        ReadView::Overview,
        &ReadViewOptions {
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect_err("overview has no stub to bypass");
    assert!(
        misuse.to_string().contains("does not apply to this view"),
        "{misuse}"
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn partial_range_misses_reemit_and_widen_the_head() {
    let vault = temp_vault("cache-partial");
    write_doc(&vault, "docs/a.md", &body_doc(20));
    let narrow = read_view(
        &vault,
        "docs/a.md",
        ReadView::Slice,
        &ReadViewOptions {
            range: Some((9, 12)),
            ..ReadViewOptions::default()
        },
    )
    .expect("narrow first");
    let ReadViewResult::Slice(narrow_result) = &narrow else {
        panic!("narrow slice first: {narrow:?}");
    };
    assert_eq!(narrow_result.range, Some((9, 12)));

    // A wider request is NOT covered by the narrow head: re-emit.
    let wider = read_view(
        &vault,
        "docs/a.md",
        ReadView::Slice,
        &ReadViewOptions {
            range: Some((9, 25)),
            ..ReadViewOptions::default()
        },
    )
    .expect("wider request");
    let ReadViewResult::Slice(wide_result) = &wider else {
        panic!("an uncovered span re-emits: {wider:?}");
    };
    assert_eq!(wide_result.range, Some((9, 25)));
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 0);

    // The head now covers the wide span; the old narrow span stubs.
    let back = read_view(
        &vault,
        "docs/a.md",
        ReadView::Slice,
        &ReadViewOptions {
            range: Some((9, 12)),
            ..ReadViewOptions::default()
        },
    )
    .expect("covered again");
    let ReadViewResult::FileUnchanged(stub) = &back else {
        panic!("the widened head covers the old span: {back:?}");
    };
    assert_eq!(stub.previous_range, Some((9, 25)));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn instruction_and_readme_files_never_serve_the_stub() {
    // AGENTS.md (and friends) always re-emit: staleness is always
    // visible for instruction surfaces.
    let vault = temp_vault("cache-exempt");
    write_doc(&vault, "AGENTS.md", "# Instructions\n\nalways fresh\n");
    let options = ReadViewOptions::default();
    for round in 0..2 {
        let view = read_view(&vault, "./AGENTS.md", ReadView::Full, &options)
            .expect("instruction read always succeeds");
        assert!(
            matches!(view, ReadViewResult::Full(_)),
            "round {round}: exemption forbids the stub: {view:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn caches_are_per_vault_and_per_path() {
    // The same relative path in two vaults never crosses; sibling docs
    // never cross within one vault.
    let one = temp_vault("cache-vault1");
    let two = temp_vault("cache-vault2");
    write_doc(&one, "docs/a.md", &body_doc(4));
    write_doc(&one, "docs/b.md", &body_doc(6));
    write_doc(&two, "docs/a.md", &body_doc(8));
    let options = ReadViewOptions::default();
    let first = read_view(&one, "docs/a.md", ReadView::Full, &options).expect("vault1 a");
    assert!(
        matches!(first, ReadViewResult::Full(ref read) if read.title == "Cached"),
        "{first:?}"
    );
    let sibling = read_view(&one, "docs/b.md", ReadView::Full, &options).expect("vault1 b");
    assert!(
        matches!(sibling, ReadViewResult::Full(ref read) if read.total_lines == 13),
        "a sibling path never crosses: {sibling:?}"
    );
    let other = read_view(&two, "docs/a.md", ReadView::Full, &options).expect("vault2 a");
    assert!(
        matches!(other, ReadViewResult::Full(ref read) if read.total_lines == 15),
        "another vault never crosses: {other:?}"
    );
    assert_eq!(nask_core::unified::read_cache_hits(&one.root), 0);
    assert_eq!(nask_core::unified::read_cache_hits(&two.root), 0);
    fs::remove_dir_all(&one.root).ok();
    fs::remove_dir_all(&two.root).ok();
}

#[test]
fn lru_eviction_drops_the_oldest_entries_at_the_cap() {
    let vault = temp_vault("cache-evict");
    let files: Vec<String> = (0..(nask_core::unified::READ_CACHE_MAX_ENTRIES + 4))
        .map(|index| format!("docs/gen-{index:03}.md"))
        .collect();
    for relative in &files {
        write_doc(&vault, relative, &format!("# generated\ntext {relative}\n"));
    }
    let options = ReadViewOptions::default();
    // Prime every file, oldest first.
    for relative in &files {
        let view = read_view(&vault, relative, ReadView::Full, &options)
            .unwrap_or_else(|error| panic!("prime {relative}: {error}"));
        assert!(matches!(view, ReadViewResult::Full(_)));
    }
    // The first files were evicted by the cap: their reads re-emit, and
    // the LAST file (still resident... now itself under pressure, so it
    // also re-emits) — the invariant probed here is the BOUND: at no
    // point does the cache confuse a non-resident path for a hit.
    let oldest = read_view(&vault, &files[0], ReadView::Full, &options).expect("evicted read");
    assert!(
        matches!(oldest, ReadViewResult::Full(_)),
        "an evicted entry re-emits fresh"
    );
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn bodyless_and_metadata_views_never_stub_and_empty_files_stub_with_none() {
    let vault = temp_vault("cache-meta");
    let _imported = nask_core::doc::create_doc(&vault, "doc", "Meta Probe", None).expect("doc");
    let imported_ref = "docs/knowledge/meta-probe.md".to_string();
    write_doc(&vault, "docs/empty.md", "");
    let options = ReadViewOptions::default();
    // Metadata views always re-emit (bounded structure reads).
    for _ in 0..2 {
        let view = read_view(&vault, &imported_ref, ReadView::Meta, &options).expect("meta");
        assert!(matches!(view, ReadViewResult::Meta(_)), "{view:?}");
    }
    // An empty file stubs with previous_range None.
    write_doc(&vault, "docs/empty.md", "");
    let _ = read_view(&vault, "docs/empty.md", ReadView::Full, &options).expect("empty prime");
    let stub = read_view(&vault, "docs/empty.md", ReadView::Full, &options).expect("empty again");
    let ReadViewResult::FileUnchanged(empty_stub) = &stub else {
        panic!("an empty file stubs: {stub:?}");
    };
    assert_eq!(empty_stub.previous_range, None);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn version_tokens_change_when_file_bytes_change() {
    // Version-keyed invalidation needs real hashes: distinct bytes give
    // distinct tokens even for same-length bodies.
    let vault = temp_vault("cache-keying");
    write_doc(&vault, "docs/a.md", &body_doc(5));
    let options = ReadViewOptions::default();
    let first = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("first");
    let ReadViewResult::Full(first_read) = &first else {
        panic!("first read: {first:?}");
    };
    let first_version = first_read.version.clone();
    write_doc(&vault, "docs/a.md", "line one\nline two\n");
    let second = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("second");
    let ReadViewResult::Full(second_read) = &second else {
        panic!("the changed body re-emits: {second:?}");
    };
    assert_ne!(
        second_read.version, first_version,
        "distinct bytes give distinct tokens"
    );
    // The cache keyed the SECOND version's hash — a third read stubs.
    let third = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("third");
    assert!(
        matches!(third, ReadViewResult::FileUnchanged(_)),
        "{third:?}"
    );
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 1);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// the `overview` view — the deterministic whole-vault read
// ---------------------------------------------------------------------------

#[test]
fn overview_view_reports_deterministic_whole_vault_counts() {
    // `read view:overview` is the whole-vault global-sensemaking
    // read — doc/issue/archive counts, orphans/dangling with capped
    // previews, clusters, and the link-integrity summary. The `target`
    // param is unused (the overview is whole-vault); the payload is
    // deterministic for an unchanged vault (version-keyed).
    let vault = temp_vault("overview");
    nask_core::doc::create_doc_with(&vault, "doc", "A", Some("# A\n\nbody\n"), None::<&str>)
        .unwrap();
    nask_core::doc::create_doc_with(
        &vault,
        "adr",
        "B",
        Some("# B\n\nSee [[a]] and [[no-such-doc]]\n"),
        None::<&str>,
    )
    .unwrap();
    write_doc(&vault, "docs/plain-note.md", "# Plain\n\nnot a nask doc\n");
    let _issue = create_issue(&vault, "Tracked");
    let _archived = archive_an_issue(&vault, "Gone");

    let options = ReadViewOptions::default();
    let first = read_view(&vault, "docs/a.md", ReadView::Overview, &options).expect("overview");
    let ReadViewResult::Overview(overview) = &first else {
        panic!("expected the overview view: {first:?}");
    };
    let version = overview.version.clone();

    // Doc-side counts: 2 nask docs + 1 unimported markdown file.
    assert_eq!(overview.docs.total, 2, "nask doc count");
    assert_eq!(overview.docs.unimported, 1, "plain markdown is unimported");
    let by_type: Vec<(&str, usize)> = overview
        .docs
        .by_type
        .iter()
        .map(|(name, count)| (name.as_str(), *count))
        .collect();
    assert!(
        by_type.contains(&("doc", 1)) && by_type.contains(&("adr", 1)),
        "per-type counts: {by_type:?}"
    );

    // Issue-side counts: 1 live tracked issue + 1 archived.
    assert_eq!(overview.issues.total, 1, "live issues");
    assert!(
        overview
            .issues
            .by_status
            .iter()
            .any(|(status, count)| status == "open" && *count == 1),
        "status distribution: {:?}",
        overview.issues.by_status
    );
    assert_eq!(overview.archived, 1, "closed-archived issues");

    // Version-keyed determinism: an unchanged vault serves the same token.
    let second =
        read_view(&vault, "docs/a.md", ReadView::Overview, &options).expect("overview again");
    let ReadViewResult::Overview(again) = &second else {
        panic!("expected the overview view: {second:?}");
    };
    assert_eq!(&again.version, &version, "deterministic version token");
    assert_eq!(again, overview, "the overview payload is deterministic");

    // The `overview` view rejects per-doc params loudly (bounded surface).
    let bad = ReadViewOptions {
        section: vec!["Nope".to_string()],
        ..ReadViewOptions::default()
    };
    let err = read_view(&vault, "docs/a.md", ReadView::Overview, &bad).expect_err("param misuse");
    assert!(
        err.to_string().contains("does not apply"),
        "param misuse must be a loud invalid error: {err}"
    );

    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// full-read payload omissions: metrics, constant mode, absent defaults
// ---------------------------------------------------------------------------

#[test]
fn full_view_prunes_metrics_mode_range_and_map_defaults() {
    let vault = temp_vault("pruned-read");
    write_doc(
        &vault,
        "docs/a.md",
        "---\nid: NASK-me0001\ntype: doc\ntitle: A\n---\n\n# A\n\n## Body\n\nline one\nline two\nline three\n",
    );
    let options = ReadViewOptions::default();
    let result = read_view(&vault, "docs/a.md", ReadView::Full, &options).expect("full");
    let ReadViewResult::Full(read) = &result else {
        panic!("expected the full view: {result:?}");
    };
    let json = serde_json::to_value(read).expect("full read serializes");
    assert!(
        json.get("metrics").is_none(),
        "full read drops metrics: {json}"
    );
    assert!(
        json.get("mode").is_none(),
        "full read drops the constant mode: {json}"
    );
    assert!(
        json.get("range").is_none(),
        "absent range is omitted: {json}"
    );
    let map = json["map"].as_array().expect("map array");
    for entry in map {
        for key in ["path", "level", "start_line", "end_line"] {
            assert!(entry.get(key).is_some(), "map keeps {key}: {entry}");
        }
        assert!(
            entry.get("protected").is_none(),
            "false protected must be omitted: {entry}"
        );
        assert!(
            entry.get("links").is_none(),
            "empty links must be omitted: {entry}"
        );
    }
    let ranged = read_view(
        &vault,
        "docs/a.md",
        ReadView::Full,
        &ReadViewOptions {
            range: Some((1, 4)),
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("ranged full");
    let ReadViewResult::Full(ranged_read) = ranged else {
        panic!("expected full view");
    };
    let ranged_json = serde_json::to_value(&ranged_read).expect("serialize");
    assert_eq!(ranged_json["range"], serde_json::json!([1, 4]));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Slice access — the unique-leaf fallback and the map-free mode.
//
// Exact full-path matches keep precedence. When no entry matches the
// root-anchored path exactly, the query's LAST segment is matched
// against every section's leaf: a unique match resolves, several
// candidates reject loudly naming each one's path and line range, none
// keeps the existing loud not-found. `map_free: true` drops the
// canonical section map from `full`/`slice` payloads (`map: []`), the
// optional payload mode the read contract documents.
// ---------------------------------------------------------------------------

/// A doc whose leaf names collide across parents: `Same` appears under
/// both `One` and `Two`, and `Details` exists both as a root section
/// and as a child of `Wrap` (exact-root precedence).
fn leaf_collision_doc() -> String {
    "---\nid: NASK-leaf00\ntype: doc\ntitle: Leaves\ncreated: now\nupdated: now\n---\n\n# Details\n\nroot details body\n\n# One\n\n## Same\n\nfirst same body\n\n# Two\n\n## Same\n\nsecond same body\n\n# Wrap\n\n## Details\n\nnested details body\n".to_string()
}

#[test]
fn slice_resolves_a_unique_leaf_across_all_sections() {
    let vault = temp_vault("slice-leaf");
    write_doc(&vault, "docs/views.md", &views_doc());

    // `Data` is a child of `Views`; the bare leaf resolves to it.
    let out = match read_view(
        &vault,
        "views",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Data".to_string()],
            ..ReadViewOptions::default()
        },
    )
    .expect("the unique leaf fallback resolves")
    {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    // The payload echoes the RESOLVED root-anchored path, so the caller
    // sees what the fallback matched.
    assert_eq!(
        out.section.as_deref(),
        Some(["Views".to_string(), "Data".to_string()].as_slice())
    );
    assert!(
        out.lines
            .iter()
            .any(|line| line.text.contains("| Name | Qty |")),
        "the resolved slice carries the section body"
    );

    // A deeper unique leaf (`Nested` under `Views > Alpha`) resolves too.
    let nested = match read_view(
        &vault,
        "views",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Nested".to_string()],
            ..ReadViewOptions::default()
        },
    )
    .expect("the deeper unique leaf resolves")
    {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    assert_eq!(
        nested.section.as_deref(),
        Some(
            [
                "Views".to_string(),
                "Alpha".to_string(),
                "Nested".to_string()
            ]
            .as_slice()
        )
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slice_exact_root_precedence_beats_the_leaf_fallback() {
    let vault = temp_vault("slice-root-precedence");
    write_doc(&vault, "docs/leaves.md", &leaf_collision_doc());

    // `Details` exactly matches the ROOT section, so the exact match
    // wins over the nested `Wrap > Details`.
    let out = match read_view(
        &vault,
        "leaves",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Details".to_string()],
            ..ReadViewOptions::default()
        },
    )
    .expect("the exact root match resolves")
    {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("expected slice view, got {other:?}"),
    };
    assert_eq!(
        out.section.as_deref(),
        Some(["Details".to_string()].as_slice())
    );
    assert!(
        out.lines
            .iter()
            .any(|line| line.text.contains("root details body")),
        "the root section's body is served, not the nested one"
    );
    assert!(
        !out.lines
            .iter()
            .any(|line| line.text.contains("nested details body")),
        "the nested section stays out"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slice_leaf_ambiguity_rejects_with_named_candidates() {
    let vault = temp_vault("slice-leaf-ambiguous");
    write_doc(&vault, "docs/leaves.md", &leaf_collision_doc());

    // No exact `Same` path exists; two sections carry the leaf.
    let error = read_view(
        &vault,
        "leaves",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Same".to_string()],
            ..ReadViewOptions::default()
        },
    )
    .expect_err("an ambiguous leaf must reject loudly");
    let message = error.to_string();
    assert!(message.to_lowercase().contains("ambiguous"), "{message}");
    assert!(
        message.contains("One > Same"),
        "names candidate one: {message}"
    );
    assert!(
        message.contains("Two > Same"),
        "names candidate two: {message}"
    );
    assert!(message.contains("line"), "carries line context: {message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slice_unknown_leaf_stays_loud_and_names_the_document_shape() {
    let vault = temp_vault("slice-leaf-missing");
    write_doc(&vault, "docs/views.md", &views_doc());

    let error = read_view(
        &vault,
        "views",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Nowhere".to_string()],
            ..ReadViewOptions::default()
        },
    )
    .expect_err("an unknown leaf must reject loudly");
    let message = error.to_string();
    assert!(message.contains("Nowhere"), "{message}");
    assert!(
        message.contains("Views"),
        "the error lists found headings: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn map_free_reads_drop_the_section_map_from_full_and_slice() {
    let vault = temp_vault("map-free");
    write_doc(&vault, "docs/views.md", &views_doc());

    // full: map-free drops the canonical map, everything else stays.
    let full = read_view(
        &vault,
        "views",
        ReadView::Full,
        &ReadViewOptions {
            map_free: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("map-free full read");
    let ReadViewResult::Full(read) = full else {
        panic!("expected a full payload");
    };
    assert!(read.map.is_empty(), "the map is dropped: {:?}", read.map);
    assert!(!read.read.lines.is_empty(), "the body still serves");
    assert!(
        read.read.version.starts_with("sha256:"),
        "the version token survives"
    );

    // slice: map-free drops the map but the resolved slice resolves.
    // (`refresh` bypasses the repeated-read stub the preceding full read
    // of the same unchanged doc would otherwise serve.)
    let sliced = read_view(
        &vault,
        "views",
        ReadView::Slice,
        &ReadViewOptions {
            section: vec!["Views".to_string(), "Data".to_string()],
            map_free: true,
            refresh: true,
            ..ReadViewOptions::default()
        },
    )
    .expect("map-free slice");
    let ReadViewResult::Slice(slice) = sliced else {
        panic!("expected a slice payload");
    };
    assert!(slice.map.is_empty(), "the map is dropped: {:?}", slice.map);
    assert!(
        slice
            .lines
            .iter()
            .any(|line| line.text.contains("| Name | Qty |")),
        "the slice lines still serve"
    );

    // The map view serves the map BY DEFINITION — map_free contradicts.
    let error = read_view(
        &vault,
        "views",
        ReadView::Map,
        &ReadViewOptions {
            map_free: true,
            ..ReadViewOptions::default()
        },
    )
    .expect_err("map_free on the map view must reject loudly");
    assert!(error.to_string().contains("map"), "{error}");

    // A view that carries no map rejects the parameter like any other
    // wrong-view parameter.
    let error = read_view(
        &vault,
        "views",
        ReadView::Meta,
        &ReadViewOptions {
            map_free: true,
            ..ReadViewOptions::default()
        },
    )
    .expect_err("map_free on meta must reject loudly");
    assert!(error.to_string().contains("map_free"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// view=markdown — the cooked read: the canonical document text (the
// version preimage) for every target kind
// ---------------------------------------------------------------------------

/// The cooked read of one target, unwrapped.
fn markdown_of(vault: &Vault, target: &str) -> nask_core::unified::ReadMarkdownResult {
    match read_view(
        vault,
        target,
        ReadView::Markdown,
        &ReadViewOptions::default(),
    )
    .expect("markdown view")
    {
        nask_core::unified::ReadViewResult::Markdown(payload) => payload,
        other => panic!("markdown payload expected, got {other:?}"),
    }
}

#[test]
fn markdown_view_serves_the_canonical_text_and_the_version_preimage() {
    let vault = temp_vault("markdown");
    write_doc(&vault, "docs/views.md", &views_doc());
    let issue = create_issue(&vault, "Live tracked");
    let archived = archive_an_issue(&vault, "Archived tracked");
    write_doc(&vault, "notes/plain.md", "# Plain\n\nplain body\n");

    // Doc: the served content is the doc's canonical text (to_markdown),
    // and the version is its SHA-256 preimage.
    let doc = nask_core::doc::read_doc(&vault, "views").expect("doc");
    let expected = doc.doc.to_markdown();
    let out = markdown_of(&vault, "views");
    assert_eq!(out.content, expected, "doc content is the canonical text");
    assert_eq!(out.id.as_deref(), Some("NASK-rrrr00"));
    assert_eq!(
        out.version,
        nask_core::edit_batch::version_for(&out.content),
        "sha256(content) == version for a doc"
    );

    // Live issue: render_issue is the version preimage.
    let live = nask_core::issue::read_issue(&vault, &issue.id).expect("live issue");
    let out = markdown_of(&vault, &issue.id);
    assert_eq!(out.content, nask_core::issue::render_issue(&live));
    assert_eq!(out.id.as_deref(), Some(issue.id.as_str()));
    assert_eq!(
        out.version,
        nask_core::edit_batch::version_for(&out.content),
        "sha256(content) == version for a live issue"
    );

    // Archived issue: the record renders through the same seam.
    let record = nask_core::issue::read_issue(&vault, &archived).expect("archived issue");
    let out = markdown_of(&vault, &archived);
    assert_eq!(out.content, nask_core::issue::render_issue(&record));
    assert_eq!(out.id.as_deref(), Some(archived.as_str()));
    assert_eq!(
        out.version,
        nask_core::edit_batch::version_for(&out.content),
        "sha256(content) == version for an archived issue"
    );

    // Plain Markdown: the raw text; no frontmatter id exists.
    let out = markdown_of(&vault, "notes/plain.md");
    assert_eq!(out.content, "# Plain\n\nplain body\n");
    assert_eq!(out.id, None);
    assert_eq!(
        out.version,
        nask_core::edit_batch::version_for(&out.content),
        "sha256(content) == version for plain Markdown"
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_and_version_views_resolve_the_reference_once() {
    // The cooked and token views carry the resolved target: a bare
    // `x.md` reference names the same document every other view serves,
    // including a doc in a subdirectory (the raw string is never
    // re-resolved by a second resolver with different rules).
    let vault = temp_vault("markdown-bare");
    write_doc(&vault, "docs/sub/nested.md", &views_doc());

    let full = read(
        &vault,
        "nested.md",
        nask_core::unified::UnifiedReadOptions::default(),
    )
    .expect("full view accepts the bare .md form");
    let expected_path = full.read.path;

    let markdown = markdown_of(&vault, "nested.md");
    assert_eq!(markdown.id.as_deref(), Some("NASK-rrrr00"));
    assert_eq!(markdown.content, views_doc());
    assert_eq!(
        markdown.version,
        nask_core::edit_batch::version_for(&markdown.content)
    );

    let version = match read_view(
        &vault,
        "nested.md",
        ReadView::Version,
        &ReadViewOptions::default(),
    )
    .expect("version view accepts the bare .md form")
    {
        nask_core::unified::ReadViewResult::Version(payload) => payload,
        other => panic!("version payload expected, got {other:?}"),
    };
    assert_eq!(version.id.as_deref(), Some("NASK-rrrr00"));
    assert_eq!(version.version, markdown.version);
    assert!(
        expected_path.ends_with("nested.md"),
        "the full view names the nested file: {}",
        expected_path.display()
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// `read`'s issue views must serve the file the shared resolver chose.
/// An issue id is not a path address: handing it to `issue::read_issue`
/// re-resolves it through `find_issue_path`, a stem matcher, so a second
/// issue file that shares the id can be served instead of the named one.
#[test]
fn issue_views_serve_the_resolved_file_when_two_files_share_an_id() {
    let vault = temp_vault("issue-views-shared-id");
    let issue = create_issue(&vault, "Original");
    let original =
        nask_core::issue::issue_path_for(&vault, None, issue.status, &issue.id, &issue.slug);

    // A second file carrying the same frontmatter id, sorting before the
    // original and therefore winning `find_issue_path`'s prefix match.
    let impostor_path = original
        .parent()
        .expect("status dir")
        .join(format!("{}-aaa-impostor.md", issue.id));
    let text = fs::read_to_string(&original).expect("read the original issue");
    let impostor_text = text
        .lines()
        .map(|line| {
            if line.starts_with("title:") {
                "title: Impostor"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&impostor_path, impostor_text).expect("write the impostor copy");

    let reference = original.display().to_string();
    let full = read(
        &vault,
        &reference,
        nask_core::unified::UnifiedReadOptions::default(),
    )
    .expect("the full view reads the named file");
    assert!(
        original.is_file() && original.file_name().unwrap() != "aaa-impostor.md",
        "fixture sanity: the reference names the original file"
    );

    let markdown = markdown_of(&vault, &reference);
    assert!(
        markdown.content.contains("title: \"Original\""),
        "the markdown view must serve the file the reference named: {}",
        markdown.content
    );
    assert_eq!(
        markdown.version, full.version,
        "full and markdown must agree on the token for one reference"
    );

    let version = match read_view(
        &vault,
        &reference,
        ReadView::Version,
        &ReadViewOptions::default(),
    )
    .expect("the version view reads the named file")
    {
        nask_core::unified::ReadViewResult::Version(payload) => payload,
        other => panic!("version payload expected, got {other:?}"),
    };
    assert_eq!(
        version.version, full.version,
        "full and version must agree on the token for one reference"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A live issue file whose name does not start with its id is a valid
/// state (`vault validate` reports only `SLUG-MISMATCH`). Every view
/// must serve it from the resolved path; re-resolving the id through the
/// stem matcher fails with `issue not found`.
#[test]
fn issue_views_serve_a_live_file_whose_name_does_not_match_its_id() {
    let vault = temp_vault("issue-views-renamed");
    let issue = create_issue(&vault, "Renamed");
    let original =
        nask_core::issue::issue_path_for(&vault, None, issue.status, &issue.id, &issue.slug);
    let renamed = original.parent().expect("status dir").join("notes.md");
    fs::rename(&original, &renamed).expect("rename the issue file");

    let reference = renamed.display().to_string();
    let full = read(
        &vault,
        &reference,
        nask_core::unified::UnifiedReadOptions::default(),
    )
    .expect("the full view serves the renamed file");

    let markdown = markdown_of(&vault, &reference);
    assert_eq!(
        markdown.version, full.version,
        "the markdown view must serve the same file as full"
    );
    assert!(
        markdown.content.contains("title: \"Renamed\""),
        "the renamed issue's text is served: {}",
        markdown.content
    );

    let version = match read_view(
        &vault,
        &reference,
        ReadView::Version,
        &ReadViewOptions::default(),
    )
    .expect("the version view serves the renamed file")
    {
        nask_core::unified::ReadViewResult::Version(payload) => payload,
        other => panic!("version payload expected, got {other:?}"),
    };
    assert_eq!(version.version, full.version);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_view_documents_the_raw_vs_canonical_divergence_on_a_hand_edited_issue() {
    // The served content is the version preimage — the canonical render —
    // not necessarily the raw file bytes: a hand-edited issue whose raw
    // shape normalizes on re-render diverges, and the served token is
    // exactly the one the issue write seam compare-and-swaps.
    let vault = temp_vault("markdown-divergence");
    let issue = create_issue(&vault, "Hand edited");
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    let mut raw = fs::read_to_string(&path).expect("raw issue");
    raw.push_str("\n\n");
    fs::write(&path, &raw).expect("hand edit");

    let out = markdown_of(&vault, &issue.id);
    assert_ne!(
        out.content, raw,
        "the canonical render normalizes the hand edit (trailing blank run)"
    );
    assert_eq!(
        out.version,
        nask_core::edit_batch::version_for(&out.content)
    );
    let parsed = nask_core::issue::read_issue(&vault, &issue.id).expect("re-read");
    assert_eq!(
        out.version,
        parsed.version(),
        "the served token is the issue write seam's CAS token"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_view_serves_uncapped_content_with_folds_and_no_markers() {
    let vault = temp_vault("markdown-caps");
    let long_line = "x".repeat(2_100);
    let doc = format!(
        "---\nid: NASK-llll00\ntype: doc\ntitle: Long\ncreated: \"2026-08-20T10:00:00Z\"\nupdated: \"2026-08-20T10:00:00Z\"\n---\n\n# Long\n\n## Body\n\n{long_line}\n\n## History\n\n- 2026-08-01T10:00:00Z created\n"
    );
    write_doc(&vault, "docs/long.md", &doc);

    let canonical = nask_core::doc::read_doc(&vault, "long")
        .expect("doc")
        .doc
        .to_markdown();
    let out = markdown_of(&vault, "long");
    assert_eq!(
        out.content, canonical,
        "byte-identical to the canonical text"
    );
    assert!(
        out.content.contains(&long_line),
        "the >2,000-char line is not truncated"
    );
    assert!(
        out.content.contains("## History"),
        "the managed fold is included"
    );
    for marker in ["[protected]", "[truncated]", "[section:"] {
        assert!(
            !out.content.contains(marker),
            "no read markers may reach content: {marker}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_view_neither_consults_nor_stores_the_read_cache() {
    let vault = temp_vault("markdown-stub");
    write_doc(&vault, "docs/views.md", &views_doc());

    // A cooked read first: it must store nothing, so the following full
    // read serves the body instead of a stub.
    let _ = markdown_of(&vault, "views");
    assert_eq!(
        nask_core::unified::read_cache_hits(&vault.root),
        0,
        "the cooked read stores no cache head"
    );
    let full =
        read_view(&vault, "views", ReadView::Full, &ReadViewOptions::default()).expect("full view");
    assert!(
        matches!(full, ReadViewResult::Full(_)),
        "the first full read serves the body, not a stub: {full:?}"
    );

    // Now the cache holds the full read; a repeated full read stubs, and
    // the cooked read must still serve the document (never consult).
    let repeated = read_view(&vault, "views", ReadView::Full, &ReadViewOptions::default())
        .expect("repeated full view");
    assert!(
        matches!(repeated, ReadViewResult::FileUnchanged(_)),
        "the repeated full read stubs: {repeated:?}"
    );
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 1);
    let out = markdown_of(&vault, "views");
    assert!(
        !out.content.is_empty(),
        "the cooked read serves the document even when the cache holds a stub head"
    );
    assert_eq!(
        nask_core::unified::read_cache_hits(&vault.root),
        1,
        "the cooked read neither consults nor stores"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Every option of the read surface, one representative value each —
/// the parameter-free views (`markdown`, `version`) reject them all.
fn all_read_options() -> Vec<(&'static str, ReadViewOptions)> {
    vec![
        (
            "range",
            ReadViewOptions {
                range: Some((1, 2)),
                ..ReadViewOptions::default()
            },
        ),
        (
            "all",
            ReadViewOptions {
                all: true,
                ..ReadViewOptions::default()
            },
        ),
        (
            "section",
            ReadViewOptions {
                section: vec!["Alpha".to_string()],
                ..ReadViewOptions::default()
            },
        ),
        (
            "rows",
            ReadViewOptions {
                rows: Some((1, 1)),
                ..ReadViewOptions::default()
            },
        ),
        (
            "depth",
            ReadViewOptions {
                depth: Some(1),
                ..ReadViewOptions::default()
            },
        ),
        (
            "edge",
            ReadViewOptions {
                edge: Some("all".to_string()),
                ..ReadViewOptions::default()
            },
        ),
        (
            "direction",
            ReadViewOptions {
                direction: Some("both".to_string()),
                ..ReadViewOptions::default()
            },
        ),
        (
            "to",
            ReadViewOptions {
                to: Some("other".to_string()),
                ..ReadViewOptions::default()
            },
        ),
        (
            "refresh",
            ReadViewOptions {
                refresh: true,
                ..ReadViewOptions::default()
            },
        ),
        (
            "map_free",
            ReadViewOptions {
                map_free: true,
                ..ReadViewOptions::default()
            },
        ),
    ]
}

/// Assert a parameter-free view rejects every wrong-view parameter
/// loudly, naming itself and the parameter.
fn assert_all_parameters_reject(vault: &Vault, target: &str, view: ReadView, name: &str) {
    for (param, options) in all_read_options() {
        let error = read_view(vault, target, view, &options)
            .expect_err("a parameter-free view accepts no parameters");
        let message = error.to_string();
        assert!(
            message.contains(name) && message.contains(param),
            "the rejection names the view and the parameter: {message}"
        );
    }
}

#[test]
fn markdown_view_rejects_every_parameter_loudly() {
    let vault = temp_vault("markdown-params");
    write_doc(&vault, "docs/views.md", &views_doc());
    assert_all_parameters_reject(&vault, "views", ReadView::Markdown, "markdown");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// view=version — the bare version-token fetch: {view, id, version}
// ---------------------------------------------------------------------------

/// The bare version fetch of one target, unwrapped.
fn version_of(vault: &Vault, target: &str) -> nask_core::unified::ReadVersionResult {
    match read_view(
        vault,
        target,
        ReadView::Version,
        &ReadViewOptions::default(),
    )
    .expect("version view")
    {
        nask_core::unified::ReadViewResult::Version(payload) => payload,
        other => panic!("version payload expected, got {other:?}"),
    }
}

#[test]
fn version_view_serves_the_token_for_every_target_kind() {
    let vault = temp_vault("version");
    write_doc(&vault, "docs/views.md", &views_doc());
    let issue = create_issue(&vault, "Live tracked");
    let archived = archive_an_issue(&vault, "Archived tracked");
    write_doc(&vault, "notes/plain.md", "# Plain\n\nplain body\n");

    for (target, expected_id) in [
        ("views", Some("NASK-rrrr00")),
        (issue.id.as_str(), Some(issue.id.as_str())),
        (archived.as_str(), Some(archived.as_str())),
        ("notes/plain.md", None),
    ] {
        let payload = version_of(&vault, target);
        assert_eq!(payload.id.as_deref(), expected_id, "{target}");
        assert!(payload.version.starts_with("sha256:"), "{target}");
        // The bare token is exactly the cooked read's token for the same
        // target (one canonical version, two shapes).
        let markdown = markdown_of(&vault, target);
        assert_eq!(
            payload.version, markdown.version,
            "{target}: the bare token equals the cooked read's token"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn version_view_payload_is_constant_cost_and_never_stubs() {
    let vault = temp_vault("version-cost");
    write_doc(&vault, "docs/views.md", &views_doc());

    let payload = version_of(&vault, "views");
    let wire = serde_json::to_value(&payload).unwrap();
    let object = wire.as_object().expect("object payload");
    assert_eq!(object.len(), 2, "id and version only: {wire}");
    assert!(
        object.contains_key("id") && object.contains_key("version"),
        "{wire}"
    );
    let serialized =
        serde_json::to_string(&nask_core::unified::ReadViewResult::Version(payload)).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&serialized).unwrap()["view"],
        "version"
    );
    assert!(
        serialized.len() < 400,
        "constant cost (≈120–200 B plus the id): {serialized}"
    );

    // Repeats never stub and never touch the read cache.
    let _ = version_of(&vault, "views");
    assert_eq!(nask_core::unified::read_cache_hits(&vault.root), 0);
    let again = read_view(
        &vault,
        "views",
        ReadView::Version,
        &ReadViewOptions::default(),
    )
    .expect("repeated version view");
    assert!(
        matches!(again, ReadViewResult::Version(_)),
        "the bare fetch never stubs: {again:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn version_view_rejects_every_parameter_loudly() {
    let vault = temp_vault("version-params");
    write_doc(&vault, "docs/views.md", &views_doc());
    assert_all_parameters_reject(&vault, "views", ReadView::Version, "version");
    fs::remove_dir_all(&vault.root).ok();
}

/// A declared-type document whose id is not a vault address is still a
/// document: the id shape withholds the address, never the kind. The
/// kind-gated views must serve it exactly as they serve any other doc.
#[test]
fn a_non_contract_id_keeps_the_kind_gated_meta_view_working() {
    let vault = temp_vault("noncontract-id-views");
    write_doc(
        &vault,
        "docs/legacy-import.md",
        "---\nid: \"alpha-note\"\ntype: \"doc\"\ntitle: \"Legacy Import\"\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Legacy Import\n\nbody\n",
    );

    let out = match read_view(
        &vault,
        "legacy-import",
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .expect("the meta view must serve a declared-type document")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(out.id.as_deref(), Some("alpha-note"));
    assert_eq!(out.doc_type, "doc");
    assert_eq!(out.title, "Legacy Import");
    assert!(out.path.ends_with("docs/legacy-import.md"), "{}", out.path);
}

/// The `meta` view never lies about where the metadata lives: a registered
/// file reports `source: register`, the register entry's declared type, no
/// frontmatter id and an empty field inventory.
#[test]
fn meta_reports_the_register_as_the_metadata_source() {
    let vault = temp_vault("meta-register");
    fs::write(vault.root.join("README.md"), "# Readme\n\nAuthored body.\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let out = match read_view(
        &vault,
        "README",
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .expect("meta view serves a registered doc")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(out.source, nask_core::unified::MetaSource::Register);
    assert_eq!(out.id, None, "the register entry is the identity");
    assert_eq!(
        out.doc_type, "raw",
        "the declared type comes from the entry"
    );
    assert_eq!(out.title, "Readme");
    assert!(out.fields.is_empty(), "{:?}", out.fields);
    assert!(out.path.ends_with("README.md"), "{}", out.path);

    // A docs-tree document still reports its frontmatter as the source.
    let created = nask_core::doc::create_doc(&vault, "doc", "Plain doc", None).unwrap();
    let id = created.field_str("id").unwrap();
    let out = match read_view(&vault, &id, ReadView::Meta, &ReadViewOptions::default())
        .expect("meta view serves a doc")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(out.source, nask_core::unified::MetaSource::Frontmatter);
    assert_eq!(out.id.as_deref(), Some(id.as_str()));
}

/// The `toc` and `links` views report the same absent identity the `meta`
/// view does: a register entry carries no id in its file, and the type the
/// TOC note names is the entry's declared one, never the `doc` fallback.
#[test]
fn toc_and_links_report_no_id_and_the_declared_type_for_a_registered_doc() {
    let vault = temp_vault("toc-links-register");
    fs::write(
        vault.root.join("README.md"),
        "# Readme\n\nAuthored body.\n\n## Details\n\nProse.\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let toc = match read_view(&vault, "README", ReadView::Toc, &ReadViewOptions::default())
        .expect("toc view serves a registered doc")
    {
        nask_core::unified::ReadViewResult::Toc(toc) => toc,
        other => panic!("toc view payload expected, got {other:?}"),
    };
    let payload = serde_json::to_value(&toc).expect("toc serializes");
    assert!(
        payload.get("id").is_none(),
        "a register entry carries no id: {payload}"
    );
    assert!(
        toc.note.contains("doc type raw"),
        "the note names the entry's declared type: {:?}",
        toc.note
    );

    let links = match read_view(
        &vault,
        "README",
        ReadView::Links,
        &ReadViewOptions::default(),
    )
    .expect("links view serves a registered doc")
    {
        nask_core::unified::ReadViewResult::Links(links) => links,
        other => panic!("links view payload expected, got {other:?}"),
    };
    let payload = serde_json::to_value(&links).expect("links serializes");
    assert!(
        payload.get("id").is_none(),
        "a register entry carries no id: {payload}"
    );
}

/// A register entry is the identity whatever the file's frontmatter says.
/// A registered file that still carries a stale block — an `id` and a
/// `type` the entry contradicts — reports no id on the `meta`, `toc` and
/// `links` views and the entry's declared type on the two views that
/// name one, exactly as the frontmatter-free entry does. A managed
/// docs-tree doc keeps its id on all three.
#[test]
fn a_register_entry_with_a_stale_frontmatter_block_reports_the_entry_identity() {
    let vault = temp_vault("register-stale-frontmatter");
    fs::write(
        vault.root.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\ntitle: \"Readme\"\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Readme\n\nAuthored body.\n\n## Details\n\nProse.\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let meta = match read_view(
        &vault,
        "README",
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .expect("meta view serves a registered doc")
    {
        nask_core::unified::ReadViewResult::Meta(meta) => meta,
        other => panic!("meta view payload expected, got {other:?}"),
    };
    assert_eq!(
        meta.source,
        nask_core::unified::MetaSource::Register,
        "the metadata lives in the register"
    );
    assert_eq!(meta.id, None, "the register entry is the identity");
    assert_eq!(meta.doc_type, "raw", "the declared type is the document's");
    assert!(meta.fields.is_empty(), "{:?}", meta.fields);

    let toc = match read_view(&vault, "README", ReadView::Toc, &ReadViewOptions::default())
        .expect("toc view serves a registered doc")
    {
        nask_core::unified::ReadViewResult::Toc(toc) => toc,
        other => panic!("toc view payload expected, got {other:?}"),
    };
    assert_eq!(toc.id, None, "the register entry is the identity");
    assert!(
        toc.note.contains("doc type raw"),
        "the note names the declared type: {:?}",
        toc.note
    );

    let links = match read_view(
        &vault,
        "README",
        ReadView::Links,
        &ReadViewOptions::default(),
    )
    .expect("links view serves a registered doc")
    {
        nask_core::unified::ReadViewResult::Links(links) => links,
        other => panic!("links view payload expected, got {other:?}"),
    };
    assert_eq!(links.id, None, "the register entry is the identity");

    // The register rule is the exception, not the rule: a managed
    // docs-tree doc still reports its frontmatter id on the same views.
    let created = nask_core::doc::create_doc(&vault, "doc", "Managed doc", None).unwrap();
    let id = created.field_str("id").expect("doc id");
    for view in [ReadView::Meta, ReadView::Toc, ReadView::Links] {
        let payload = match read_view(&vault, &id, view, &ReadViewOptions::default())
            .expect("the views serve a managed doc")
        {
            nask_core::unified::ReadViewResult::Meta(meta) => serde_json::to_value(&meta),
            nask_core::unified::ReadViewResult::Toc(toc) => serde_json::to_value(&toc),
            nask_core::unified::ReadViewResult::Links(links) => serde_json::to_value(&links),
            other => panic!("doc view payload expected, got {other:?}"),
        }
        .expect("payload serializes");
        assert_eq!(
            payload["id"],
            id.as_str(),
            "a managed doc keeps its id on {view:?}: {payload}"
        );
    }
}

/// The identity decision holds on every read face, not only the structured
/// views: a registered file that still carries an `id:` and a differing
/// `type:` reports no id and the declared type on the cooked (`markdown`,
/// `version`), section (`section`, `table`) and traversal (`full`, `map`,
/// `slice`) views. A managed docs-tree doc reports its own id and type on
/// the same faces.
#[test]
fn every_read_view_attributes_the_register_entry_not_the_stale_block() {
    let vault = temp_vault("register-all-views");
    fs::write(
        vault.root.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\ntitle: \"Readme\"\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Readme\n\nAuthored body.\n\n## Details\n\nProse.\n\n\
         ## Data\n\n| Name | Qty |\n| --- | --- |\n| alpha | 1 |\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();
    let managed_id = "NASK-mng001".to_string();
    write_doc(
        &vault,
        "docs/managed.md",
        "---\nid: NASK-mng001\ntype: doc\ntitle: Managed\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Managed\n\n## Details\n\nProse.\n\n\
         ## Data\n\n| Name | Qty |\n| --- | --- |\n| alpha | 1 |\n",
    );

    let registered = read_face_identities(&vault, "README");
    assert_eq!(
        registered.len(),
        7,
        "every read face is covered: {registered:?}"
    );
    let wrong: Vec<_> = registered
        .iter()
        .filter(|(face, id, doc_type)| {
            id.is_some()
                || matches!(face.as_str(), "full" | "map" | "slice")
                    && doc_type.as_deref() != Some("raw")
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "every face attributes the register entry (no id, declared type): {wrong:?}"
    );

    let managed_faces = read_face_identities(&vault, &managed_id);
    let wrong: Vec<_> = managed_faces
        .iter()
        .filter(|(face, id, doc_type)| {
            id.as_deref() != Some(managed_id.as_str())
                || matches!(face.as_str(), "full" | "map" | "slice")
                    && doc_type.as_deref() != Some("doc")
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "a managed doc keeps its own id and type on every face: {wrong:?}"
    );
}

/// One `(face, id, doc_type)` row per read view that carries identity:
/// `markdown`, `version`, `full`, `map`, `section`, `table` and `slice`.
/// The managed fixture carries a `## Details` section and a `## Data`
/// table, so the section-scoped faces resolve.
fn read_face_identities(
    vault: &Vault,
    reference: &str,
) -> Vec<(String, Option<String>, Option<String>)> {
    use nask_core::unified::ReadViewResult;
    let section = |name: &str| ReadViewOptions {
        section: vec![name.to_string()],
        ..ReadViewOptions::default()
    };
    // `full` and `slice` serve the repeated-read stub once a body has been
    // read in this process; `refresh` keeps the pin on the payload shape.
    let fresh = || ReadViewOptions {
        refresh: true,
        ..ReadViewOptions::default()
    };
    [
        ("markdown", ReadView::Markdown, ReadViewOptions::default()),
        ("version", ReadView::Version, ReadViewOptions::default()),
        ("full", ReadView::Full, fresh()),
        ("map", ReadView::Map, ReadViewOptions::default()),
        ("section", ReadView::Section, section("Details")),
        ("table", ReadView::Table, section("Data")),
        (
            "slice",
            ReadView::Slice,
            ReadViewOptions {
                refresh: true,
                ..section("Details")
            },
        ),
    ]
    .into_iter()
    .map(|(face, view, options)| {
        let (id, doc_type) = match read_view(vault, reference, view, &options)
            .unwrap_or_else(|error| panic!("`{face}` serves the target: {error}"))
        {
            ReadViewResult::Markdown(markdown) => (markdown.id, None),
            ReadViewResult::Version(version) => (version.id, None),
            ReadViewResult::Full(full) => (full.read.id, full.read.doc_type),
            ReadViewResult::Map(map) => (map.id, map.doc_type),
            ReadViewResult::Slice(slice) => (slice.id, slice.doc_type),
            ReadViewResult::Section(section) => (section.id, None),
            ReadViewResult::Table(table) => (table.id, None),
            other => panic!("`{face}` served an unexpected payload: {other:?}"),
        };
        (face.to_string(), id, doc_type)
    })
    .collect()
}

#[test]
fn map_view_lists_concrete_templated_heading_never_the_declaration() {
    let vault = temp_vault("templated-map");
    write_doc(
        &vault,
        "docs/readme.md",
        "---\nid: NASK-rrrr01\ntype: doc\ntitle: Acme\ncreated: 2026-08-20T10:00:00Z\nupdated: 2026-08-20T10:00:00Z\n---\n\n# Acme\n\n## What Acme is\n\ncontent\n",
    );
    let map = full_map(&vault, "readme");
    let paths: Vec<_> = map.iter().map(|entry| entry.path.join("/")).collect();
    assert_eq!(paths, vec!["Acme", "Acme/What Acme is"]);
    assert!(
        map.iter()
            .all(|entry| !entry.path.iter().any(|segment| segment.contains("{{"))),
        "document surfaces never show the declaration: {map:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Under a symlinked vault root the resolver canonicalizes target paths,
/// while the vault keeps the link spelling; every read view still reports
/// the canonical target vault-relative, and a wrong-kind refusal names it
/// the same way.
#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture walks every read view under the symlinked root"
)]
fn read_views_and_wrong_kind_project_canonical_paths_under_a_symlinked_root() {
    use std::os::unix::fs::symlink;

    let vault = temp_vault("symlinked-root");
    write_doc(&vault, "docs/views.md", &views_doc());
    let issue = create_issue(&vault, "Tracked");
    let link = vault.root.with_file_name(format!(
        "{}-link",
        vault.root.file_name().unwrap().to_string_lossy()
    ));
    if symlink(&vault.root, &link).is_err() {
        fs::remove_dir_all(&vault.root).ok();
        return;
    }
    let linked = Vault::discover(&link).expect("discover through the link");
    let doc_path = std::path::PathBuf::from("docs/views.md");

    // Slice first: after a full read the same span would serve the
    // unchanged stub instead of the slice payload.
    let slice_options = ReadViewOptions {
        section: vec!["Views".to_string(), "Data".to_string()],
        ..ReadViewOptions::default()
    };
    let slice =
        match read_view(&linked, "views", ReadView::Slice, &slice_options).expect("slice view") {
            ReadViewResult::Slice(slice) => slice,
            other => panic!("expected slice view, got {other:?}"),
        };
    assert_eq!(slice.path, doc_path);
    assert!(!slice.path.is_absolute(), "{}", slice.path.display());

    let full = match read_view(
        &linked,
        "views",
        ReadView::Full,
        &ReadViewOptions::default(),
    )
    .expect("full view")
    {
        ReadViewResult::Full(full) => full,
        other => panic!("expected full view, got {other:?}"),
    };
    assert_eq!(full.read.path, doc_path);
    assert!(
        !full.read.path.is_absolute(),
        "{}",
        full.read.path.display()
    );

    let stub = match read_view(
        &linked,
        "views",
        ReadView::Full,
        &ReadViewOptions::default(),
    )
    .expect("repeated full view")
    {
        ReadViewResult::FileUnchanged(stub) => stub,
        other => panic!("expected unchanged stub, got {other:?}"),
    };
    assert_eq!(stub.path, doc_path);
    assert!(!stub.path.is_absolute(), "{}", stub.path.display());

    let map = match read_view(&linked, "views", ReadView::Map, &ReadViewOptions::default())
        .expect("map view")
    {
        ReadViewResult::Map(map) => map,
        other => panic!("expected map view, got {other:?}"),
    };
    assert_eq!(map.path, doc_path);
    assert!(!map.path.is_absolute(), "{}", map.path.display());

    let meta = match read_view(
        &linked,
        "views",
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .expect("meta view")
    {
        ReadViewResult::Meta(meta) => meta,
        other => panic!("expected meta view, got {other:?}"),
    };
    assert_eq!(meta.path, "docs/views.md");

    let integrity = match read_view(
        &linked,
        "views",
        ReadView::Integrity,
        &ReadViewOptions::default(),
    )
    .expect("integrity view")
    {
        ReadViewResult::Integrity(integrity) => integrity,
        other => panic!("expected integrity view, got {other:?}"),
    };
    assert_eq!(integrity.path, doc_path);
    assert!(
        !integrity.path.is_absolute(),
        "{}",
        integrity.path.display()
    );

    let error = nask_core::target::resolve_doc(&linked, &issue.id).unwrap_err();
    let nask_core::target::TargetError::WrongKind { path, .. } = error else {
        panic!("a doc surface refuses an issue by kind: {error:?}");
    };
    assert_eq!(
        path,
        std::path::PathBuf::from(format!("issues/open/{}-{}.md", issue.id, issue.slug))
    );
    assert!(!path.is_absolute(), "{}", path.display());

    fs::remove_dir_all(&vault.root).ok();
}
