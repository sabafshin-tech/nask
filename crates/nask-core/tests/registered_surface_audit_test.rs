// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Surface audit of a registered document: one fixture with a docs-tree
//! document, a resolvable registered raw file, a stale register entry and
//! a plain out-of-root file walks every doc-serving surface and all three
//! spellings of the register key.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![allow(deprecated)] // tests keep calling the deprecated search API

use std::fs;
use std::path::{Path, PathBuf};

use nask_core::doc;
use nask_core::element_ops::{ElementOp, FrontmatterSetOp};
use nask_core::graph;
use nask_core::index::{self, Index, SearchScope};
use nask_core::lint;
use nask_core::target::{self, RegisterMembership, TargetKind};
use nask_core::unified::{
    self, CommentOp, MetaSource, ReadView, ReadViewOptions, ReadViewResult, UnifiedEditOp,
    UnifiedEditRequest, UnifiedReadOptions,
};
use nask_core::validate::{ValidateOptions, validate_run};
use nask_core::vault::Vault;

const SPELLINGS: [&str; 3] = ["README", "README.md", "./README.md"];

const README_BODY: &str = "# Readme\n\n\
Intro prose with a trailing space. \n\n\
## History\n\n\
Authored history prose.\n\n\
## Comments\n\n\
Authored prose, not a thread.\n\n\
- one\n\
- two\n\n\
## Related\n\n\
- [Example](https://example.com)\n\n\
## Details\n\n\
Editable body.\n\n\
See [[missing-target]] and [gone](gone.md).\n\n\
## Data\n\n\
| Name | Qty |\n\
| --- | --- |\n\
| alpha | 1 |\n";

struct AuditFixture {
    vault: Vault,
    docs_doc: PathBuf,
    readme: PathBuf,
    before: String,
}

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-registered-audit-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "TEST").expect("vault init")
}

fn register_entries(vault: &Vault, keys: &[&str]) {
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n");
    for key in keys {
        config.push_str("  ");
        config.push_str(key);
        config.push_str(": raw\n");
    }
    fs::write(&config_path, config).unwrap();
}

fn build_fixture() -> AuditFixture {
    let vault = temp_vault("surface");
    let created = doc::create_doc_with(
        &vault,
        "doc",
        "Managed docs",
        Some(
            "# Managed docs\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n\
             ## Related\n\n- Related docs: [[README]]\n",
        ),
        None::<&str>,
    )
    .expect("docs-tree doc");
    let readme = vault.root.join("README.md");
    fs::write(&readme, README_BODY).unwrap();
    fs::write(
        vault.root.join("NOTES.md"),
        "# Notes\n\nUnregistered prose.\n",
    )
    .unwrap();
    register_entries(&vault, &["README.md", "GONE.md"]);
    let before = fs::read_to_string(&readme).unwrap();
    AuditFixture {
        vault,
        docs_doc: created.path,
        readme,
        before,
    }
}

fn read_views(docs_doc: &Path) -> Vec<(ReadView, ReadViewOptions)> {
    let section = |name: &str| ReadViewOptions {
        section: vec![name.to_string()],
        ..ReadViewOptions::default()
    };
    let fresh = || ReadViewOptions {
        refresh: true,
        ..ReadViewOptions::default()
    };
    vec![
        (ReadView::Full, fresh()),
        (ReadView::Map, ReadViewOptions::default()),
        (
            ReadView::Slice,
            ReadViewOptions {
                refresh: true,
                ..section("Details")
            },
        ),
        (ReadView::Markdown, ReadViewOptions::default()),
        (ReadView::Version, ReadViewOptions::default()),
        (ReadView::Meta, ReadViewOptions::default()),
        (ReadView::Section, section("Details")),
        (ReadView::Table, section("Data")),
        (ReadView::Toc, ReadViewOptions::default()),
        (ReadView::Links, ReadViewOptions::default()),
        (ReadView::Integrity, ReadViewOptions::default()),
        (ReadView::Neighbors, ReadViewOptions::default()),
        (
            ReadView::Path,
            ReadViewOptions {
                to: Some(docs_doc.display().to_string()),
                ..ReadViewOptions::default()
            },
        ),
    ]
}

#[expect(
    clippy::too_many_lines,
    reason = "one audit walk over one shared fixture: each surface's assertions share the fixture state and the byte-equality reference"
)]
#[test]
fn registered_doc_surface_audit_walks_every_surface_and_spelling() {
    let fixture = build_fixture();
    let vault = &fixture.vault;
    let canonical_readme = fs::canonicalize(&fixture.readme).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config_before = fs::read_to_string(&config_path).unwrap();

    // Resolver classification and protection context on every spelling.
    for spelling in SPELLINGS {
        let target = target::resolve(vault, spelling)
            .unwrap_or_else(|error| panic!("resolve {spelling:?}: {error}"));
        assert_eq!(target.kind(), TargetKind::ImportedDoc, "{spelling}");
        assert_eq!(target.identifier(), None, "{spelling}");
        assert_eq!(target.path(), canonical_readme.as_path(), "{spelling}");
        let context = target.protection_context(vault);
        assert_eq!(context.kind(), TargetKind::ImportedDoc, "{spelling}");
        assert_eq!(
            context.register(),
            RegisterMembership::Registered,
            "{spelling}"
        );
        assert!(!context.owns_managed_sections(), "{spelling}");
        for title in ["History", "Comments", "Related"] {
            assert_eq!(
                target::classify_section(context, title),
                None,
                "{spelling}: {title} is authored content"
            );
        }
        let ranges = target::protected_ranges_for(vault, &target, &fixture.before)
            .unwrap_or_else(|error| panic!("protected ranges {spelling:?}: {error}"));
        assert!(ranges.is_empty(), "{spelling}: {ranges:?}");

        let read = unified::read(vault, spelling, UnifiedReadOptions::default())
            .unwrap_or_else(|error| panic!("read {spelling:?}: {error}"));
        assert_eq!(read.target, TargetKind::ImportedDoc, "{spelling}");
        assert!(read.read.hidden.is_empty(), "{spelling}");
        assert_eq!(read.read.hidden_hint, None, "{spelling}");
        assert!(
            read.map.iter().all(|entry| !entry.protected),
            "{spelling}: {:?}",
            read.map
        );

        for (view, options) in read_views(&fixture.docs_doc) {
            let result = unified::read_view(vault, spelling, view, &options)
                .unwrap_or_else(|error| panic!("{spelling} {view:?}: {error}"));
            match result {
                ReadViewResult::Full(full) => {
                    assert_eq!(full.read.id, None, "{spelling} full");
                    assert_eq!(
                        full.read.doc_type.as_deref(),
                        Some("raw"),
                        "{spelling} full"
                    );
                    assert!(full.read.hidden.is_empty(), "{spelling} full");
                }
                ReadViewResult::Map(map) => {
                    assert_eq!(map.id, None, "{spelling} map");
                    assert_eq!(map.doc_type.as_deref(), Some("raw"), "{spelling} map");
                }
                ReadViewResult::Slice(slice) => {
                    assert_eq!(slice.id, None, "{spelling} slice");
                    assert_eq!(slice.doc_type.as_deref(), Some("raw"), "{spelling} slice");
                }
                ReadViewResult::Markdown(markdown) => {
                    assert_eq!(markdown.id, None, "{spelling} markdown");
                }
                ReadViewResult::Version(version) => {
                    assert_eq!(version.id, None, "{spelling} version");
                }
                ReadViewResult::Meta(meta) => {
                    assert_eq!(meta.source, MetaSource::Register, "{spelling} meta");
                    assert_eq!(meta.id, None, "{spelling} meta");
                    assert_eq!(meta.doc_type, "raw", "{spelling} meta");
                    assert!(meta.fields.is_empty(), "{spelling} meta: {:?}", meta.fields);
                }
                ReadViewResult::Section(section) => {
                    assert_eq!(section.id, None, "{spelling} section");
                }
                ReadViewResult::Table(table) => {
                    assert_eq!(table.id, None, "{spelling} table");
                }
                ReadViewResult::Toc(toc) => {
                    assert_eq!(toc.id, None, "{spelling} toc");
                }
                ReadViewResult::Links(links) => {
                    assert_eq!(links.id, None, "{spelling} links");
                }
                ReadViewResult::Integrity(integrity) => {
                    assert_eq!(integrity.id, None, "{spelling} integrity");
                }
                ReadViewResult::Neighbors(neighbors) => {
                    assert_eq!(neighbors.node.path, "README.md", "{spelling} neighbors");
                    assert_eq!(neighbors.node.kind, "doc", "{spelling} neighbors");
                    assert_eq!(neighbors.node.id, None, "{spelling} neighbors");
                }
                ReadViewResult::Path(path) => {
                    assert!(path.found, "{spelling} path: {path:?}");
                    assert_eq!(
                        path.nodes.first().map(|node| node.path.as_str()),
                        Some("README.md"),
                        "{spelling} path: {path:?}"
                    );
                }
                other => panic!("{spelling} {view:?}: unexpected payload {other:?}"),
            }
        }

        // A body edit is served; the frontmatter family is refused.
        let read = unified::read(vault, spelling, UnifiedReadOptions::default()).unwrap();
        let edited = unified::edit(
            vault,
            &UnifiedEditRequest {
                target: spelling.to_string(),
                version: read.version.clone(),
                operations: vec![UnifiedEditOp::update_lines(3, 3, "Intro prose replaced.")],
                dry_run: true,
                include_text: false,
            },
        )
        .unwrap_or_else(|error| panic!("body edit {spelling:?}: {error}"));
        assert_eq!(edited.target, TargetKind::ImportedDoc, "{spelling}");
        let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "title".to_string(),
            value: "Readme".to_string(),
            string: None,
        });
        let error = unified::edit_elements(vault, spelling, "", &[op], false, false)
            .expect_err("frontmatter ops refuse a registered file");
        let message = error.to_string();
        assert!(message.contains("registered file"), "{spelling}: {message}");
        assert!(message.contains("managed_paths"), "{spelling}: {message}");

        // Comments: the read side serves an empty thread, the write side
        // refuses, and the authored heading stays ordinary prose.
        let listed = unified::comments(
            vault,
            spelling,
            CommentOp::List,
            None,
            None,
            None,
            None,
            None,
            0,
        )
        .unwrap_or_else(|error| panic!("comment list {spelling:?}: {error}"));
        assert_eq!(listed.target, TargetKind::ImportedDoc, "{spelling}");
        assert!(
            listed.comments.is_empty(),
            "{spelling}: {:?}",
            listed.comments
        );
        assert_eq!(listed.total, Some(0), "{spelling}");
        assert!(!listed.changed, "{spelling}");
        let missing = unified::comments(
            vault,
            spelling,
            CommentOp::Show,
            Some("c1"),
            None,
            None,
            None,
            None,
            0,
        )
        .expect_err("a registered file has no comments to show");
        assert!(missing.to_string().contains("c1"), "{spelling}: {missing}");
        for (op, comment_id, body) in [
            (CommentOp::Add, None, Some("a comment")),
            (CommentOp::Update, Some("c1"), Some("replacement")),
        ] {
            let error =
                unified::comments(vault, spelling, op, comment_id, body, None, None, None, 0)
                    .expect_err("comment writes refuse a registered file");
            let message = error.to_string();
            assert!(message.contains("registered file"), "{spelling}: {message}");
        }

        // Delete/restore refuse before the version gate.
        for error in [
            doc::delete_doc_checked(vault, spelling, "").expect_err("delete refuses"),
            doc::delete_doc(vault, spelling).expect_err("tokenless delete refuses"),
            doc::restore_doc(vault, spelling).expect_err("restore refuses"),
        ] {
            assert!(
                error.to_string().contains("registered file"),
                "{spelling}: {error}"
            );
        }

        // Category moves refuse; a rename across the content-root boundary
        // refuses naming both routes and the explicit remedies.
        let error = doc::set_doc_category_checked(vault, spelling, "", "projects")
            .expect_err("category set refuses");
        let message = error.to_string();
        assert!(
            message.contains("doc category set"),
            "{spelling}: {message}"
        );
        assert!(message.contains("registered file"), "{spelling}: {message}");
        let version = doc::read_doc(vault, spelling).unwrap().version();
        let error = doc::doc_rename_checked_with_destination(
            vault,
            spelling,
            None,
            Some("docs/readme.md"),
            &version,
        )
        .expect_err("a boundary crossing refuses");
        assert!(
            matches!(error, doc::DocError::RenameBoundary(_)),
            "{spelling}: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("content-root boundary"),
            "{spelling}: {message}"
        );
        assert!(message.contains("doc unmanage"), "{spelling}: {message}");
        assert!(message.contains("git mv"), "{spelling}: {message}");
        assert!(message.contains("doc import"), "{spelling}: {message}");
        assert!(!message.contains("NASK-"), "{spelling}: {message}");
    }

    // Every refusal left the file and the register byte-identical.
    assert_eq!(fs::read_to_string(&fixture.readme).unwrap(), fixture.before);
    assert_eq!(fs::read_to_string(&config_path).unwrap(), config_before);
    assert!(fixture.readme.is_file(), "the file stays in place");
    assert!(
        !vault.docs_dir().join("readme.md").exists(),
        "nothing landed in the docs tree"
    );

    // Listing: the registered file is a doc row, never unimported; the
    // stale entry and the plain out-of-root file are absent.
    let listing = doc::list_docs(vault, None).unwrap();
    assert_eq!(listing.docs.len(), 2, "{:?}", listing.docs);
    let readme_row = listing
        .docs
        .iter()
        .find(|row| row.path == fixture.readme)
        .expect("the registered file is listed");
    assert_eq!(doc::reported_id(vault, readme_row), None);
    assert_eq!(doc::reported_type(vault, readme_row), "raw");
    assert!(listing.unimported.is_empty(), "{:?}", listing.unimported);
    assert!(listing.errors.is_empty(), "{:?}", listing.errors);
    let raw_rows = doc::list_docs(vault, Some("raw")).unwrap();
    assert_eq!(raw_rows.docs.len(), 1, "{:?}", raw_rows.docs);
    assert_eq!(raw_rows.docs[0].path, fixture.readme);
    let typed_rows = doc::list_docs(vault, Some("doc")).unwrap();
    assert_eq!(typed_rows.docs.len(), 1, "{:?}", typed_rows.docs);
    assert_eq!(typed_rows.docs[0].path, fixture.docs_doc);

    // Overview: conformant docs-tree docs plus resolvable registered docs,
    // broken out by type and source; the stale entry and plain file count
    // nowhere.
    let overview = graph::vault_overview(vault).expect("overview builds");
    assert_eq!(overview.docs.total, 2, "{overview:?}");
    assert_eq!(
        overview.docs.by_type,
        vec![("doc".to_string(), 1), ("raw".to_string(), 1)],
        "{overview:?}"
    );
    assert_eq!(overview.docs.by_source.frontmatter, 1, "{overview:?}");
    assert_eq!(overview.docs.by_source.register, 1, "{overview:?}");
    assert_eq!(overview.docs.unimported, 0, "{overview:?}");
    let counts = nask_core::vault::vault_counts(vault).expect("vault counts");
    assert_eq!(counts.docs_tree, 1, "{counts:?}");
    assert_eq!(counts.managed_entries, 1, "{counts:?}");
    assert_eq!(counts.doc_count(), 2, "{counts:?}");
    assert_eq!(counts.managed_doc_count(), 1, "{counts:?}");
    assert_eq!(counts.issue_count(), 0, "{counts:?}");

    // Graph and index: the registered file is one doc node with its
    // declared type; the stale and plain files join neither.
    let graph = graph::build_vault_graph(vault).expect("graph builds");
    let node = graph
        .nodes()
        .iter()
        .find(|node| node.path == "README.md")
        .expect("the registered file is a graph node");
    assert_eq!(node.doc_type.as_deref(), Some("raw"));
    assert_eq!(node.id, None);
    assert_eq!(graph.node_kind_of("README.md"), "doc");
    assert!(
        graph
            .nodes()
            .iter()
            .all(|node| node.path != "GONE.md" && node.path != "NOTES.md"),
        "stale and plain files are not nodes: {:?}",
        graph
            .nodes()
            .iter()
            .map(|node| &node.path)
            .collect::<Vec<_>>()
    );
    index::build(vault).expect("index builds");
    let index = Index::open(vault)
        .expect("open index")
        .expect("built index");
    let hits = index
        .search_scoped("", SearchScope::Docs, Some("raw"), None, None, 20)
        .expect("search docs");
    let readme_hit = hits
        .iter()
        .find(|hit| hit.path == std::path::Path::new("README.md"))
        .expect("the registered file is indexed as a doc");
    assert_eq!(readme_hit.doc_type, "raw");
    assert_eq!(readme_hit.title, "Readme");
    assert!(
        hits.iter()
            .all(|hit| hit.path != std::path::Path::new("NOTES.md")),
        "the plain out-of-root file is not indexed: {:?}",
        hits.iter().map(|hit| &hit.path).collect::<Vec<_>>()
    );

    // Whole-vault validate includes the docs-tree doc, the registered file
    // and the stale-entry finding; a scoped or explicit call stays scoped.
    let whole = validate_run(
        vault,
        &ValidateOptions {
            paths: &[],
            findings_only: false,
        },
    )
    .expect("whole-vault validate");
    assert_eq!(
        whole.validated, 2,
        "docs-tree doc plus registered file: {:?}",
        whole.findings
    );
    assert!(whole.violations.is_empty(), "{:?}", whole.violations);
    let readme_report = whole
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("registered report");
    assert!(
        readme_report
            .findings
            .iter()
            .any(|finding| finding.rule == "WIKILINK"),
        "{:?}",
        readme_report.findings
    );
    assert!(
        readme_report
            .findings
            .iter()
            .all(|finding| finding.rule != "SCHEMA" && finding.rule != "SECTIONS"),
        "{:?}",
        readme_report.findings
    );
    for rule in ["RELATED", "HISTORY", "COMMENTS"] {
        assert!(
            readme_report
                .findings
                .iter()
                .all(|finding| finding.rule != rule),
            "a registered file's authored tail headings are ordinary prose ({rule}): {:?}",
            readme_report.findings
        );
    }
    let stale = whole
        .findings
        .iter()
        .find(|report| report.path == "GONE.md")
        .expect("the stale register entry is the whole-vault finding");
    assert!(
        stale
            .findings
            .iter()
            .any(|finding| finding.rule == "MANAGED-STALE"),
        "{:?}",
        stale.findings
    );
    let scoped_doc = validate_run(
        vault,
        &ValidateOptions {
            paths: std::slice::from_ref(&fixture.docs_doc),
            findings_only: false,
        },
    )
    .expect("scoped docs validate");
    assert_eq!(scoped_doc.validated, 1);
    assert!(
        scoped_doc
            .findings
            .iter()
            .all(|report| report.path != "GONE.md" && report.path != "README.md"),
        "{:?}",
        scoped_doc.findings
    );
    for spelling in ["README.md", "./README.md"] {
        let paths = [PathBuf::from(spelling)];
        let run = validate_run(
            vault,
            &ValidateOptions {
                paths: &paths,
                findings_only: false,
            },
        )
        .unwrap_or_else(|error| panic!("explicit validate {spelling:?}: {error}"));
        assert_eq!(run.validated, 1, "{spelling:?}");
        assert!(
            run.findings
                .iter()
                .any(|report| report.path.ends_with("README.md")),
            "{spelling:?}: {:?}",
            run.findings
        );
        assert!(
            run.findings.iter().all(|report| report.path != "GONE.md"),
            "{spelling:?}: a scoped call stays scoped: {:?}",
            run.findings
        );
    }
    // A bare stem is a name, not an explicit path: the validate and lint
    // path leg rejects it as not-found without turning the call into a
    // whole-vault run.
    let bare_paths = [PathBuf::from("README")];
    let error =
        lint::resolve_targets(vault, &bare_paths).expect_err("a bare stem is not an explicit path");
    assert!(
        matches!(error, lint::LintError::PathNotFound { .. }),
        "{error:?}"
    );
    let error = validate_run(
        vault,
        &ValidateOptions {
            paths: &bare_paths,
            findings_only: false,
        },
    )
    .expect_err("a bare stem is not an explicit validate path");
    assert!(
        matches!(error, lint::LintError::PathNotFound { .. }),
        "{error:?}"
    );

    // The whole-vault target union: docs tree, issues tree and resolvable
    // register paths, sorted and deduplicated; stale and plain excluded.
    let targets = lint::resolve_targets(vault, &[]).expect("whole-vault targets");
    let mut expected = vec![fixture.docs_doc.clone(), fixture.readme.clone()];
    expected.sort();
    assert_eq!(targets, expected);
    let mut explicit = [
        lint::resolve_targets(vault, &[PathBuf::from("README.md")]).expect("explicit path"),
        lint::resolve_targets(vault, &[PathBuf::from("./README.md")]).expect("explicit path"),
    ]
    .concat();
    explicit.sort();
    explicit.dedup();
    assert_eq!(explicit, vec![fixture.readme.clone()]);

    // The negative pin: the plain out-of-root file stays plain and every
    // doc surface refuses it.
    let plain = target::resolve(vault, "./NOTES.md").expect("plain resolves");
    assert_eq!(plain.kind(), TargetKind::PlainMarkdown);
    let wrong = target::resolve_doc(vault, "./NOTES.md").expect_err("resolve_doc refuses plain");
    assert!(matches!(
        wrong,
        target::TargetError::WrongKind {
            found: TargetKind::PlainMarkdown,
            ..
        }
    ));
    let error = unified::comments(
        vault,
        "./NOTES.md",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect_err("comments refuse plain Markdown");
    assert!(error.to_string().contains("plain Markdown"), "{error}");
    assert!(
        doc::list_docs(vault, None)
            .unwrap()
            .docs
            .iter()
            .all(|row| row.path != vault.root.join("NOTES.md"))
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn overview_by_source_emits_both_keys_at_zero_counts() {
    let vault = temp_vault("zero-sources");
    let overview = graph::vault_overview(&vault).expect("overview builds");
    assert_eq!(overview.docs.total, 0, "{overview:?}");
    assert_eq!(overview.docs.by_source.frontmatter, 0, "{overview:?}");
    assert_eq!(overview.docs.by_source.register, 0, "{overview:?}");
    let payload = serde_json::to_value(&overview).expect("overview serializes");
    let sources = &payload["docs"]["by_source"];
    assert_eq!(sources["frontmatter"], 0, "{payload}");
    assert_eq!(sources["register"], 0, "{payload}");
    assert_eq!(
        sources.as_object().map(serde_json::Map::len),
        Some(2),
        "both source keys are present at zero: {payload}"
    );
    fs::remove_dir_all(&vault.root).ok();
}
