// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Wikilink graph tests: extraction, resolution, backlinks, orphans, dangling.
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
use std::path::Path;

use nask_core::comment::comment_add;
use nask_core::doc;
use nask_core::graph::{
    ArchivedNode, Graph, GraphNode, Wikilink, build_graph, build_vault_graph,
    build_vault_graph_cached, extract_markdown_links, extract_wikilinks, is_external_url,
    scan_vault, target_resolves, vault_link_targets, vault_relative_path,
};
use nask_core::issue;
use nask_core::issue::IssueStatus;
use nask_core::target;
use nask_core::vault::{PathsConfig, Vault};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-graph-test-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A vault rooted at `dir` with default `docs/` + `issues/` paths (no
/// `.nask/` needed) — the plain-layout fixture for scan tests.
fn plain_vault(dir: &Path) -> Vault {
    Vault {
        root: dir.to_path_buf(),
        prefix: "NASK".to_string(),
        paths: PathsConfig::default(),
    }
}

// ---------------------------------------------------------------------------
// extraction
// ---------------------------------------------------------------------------

#[test]
fn extracts_plain_wikilinks() {
    assert_eq!(
        extract_wikilinks("see [[foo]] here"),
        vec![Wikilink {
            target: "foo".to_string(),
            alias: None,
            start: 4,
            end: 11,
        }]
    );
}

#[test]
fn extracts_wikilink_with_alias() {
    assert_eq!(
        extract_wikilinks("[[foo|Foo Bar]]"),
        vec![Wikilink {
            target: "foo".to_string(),
            alias: Some("Foo Bar".to_string()),
            start: 0,
            end: 15,
        }]
    );
}

#[test]
fn extracts_multiple_wikilinks() {
    assert_eq!(
        extract_wikilinks("[[a]] and [[b|c]] and [[d]]"),
        vec![
            Wikilink {
                target: "a".to_string(),
                alias: None,
                start: 0,
                end: 5,
            },
            Wikilink {
                target: "b".to_string(),
                alias: Some("c".to_string()),
                start: 10,
                end: 17,
            },
            Wikilink {
                target: "d".to_string(),
                alias: None,
                start: 22,
                end: 27,
            },
        ]
    );
}

#[test]
fn skips_escaped_wikilinks() {
    assert_eq!(
        extract_wikilinks(r"Escaped \[[not a link]] here"),
        [] as [nask_core::graph::Wikilink; 0]
    );
}

#[test]
fn odd_backslash_runs_escape_even_runs_do_not() {
    assert_eq!(
        extract_wikilinks(r"[[real]] and \[[escaped]] and \\[[still]]"),
        vec![
            Wikilink {
                target: "real".to_string(),
                alias: None,
                start: 0,
                end: 8,
            },
            Wikilink {
                target: "still".to_string(),
                alias: None,
                start: 32,
                end: 41,
            },
        ]
    );
}

#[test]
fn skips_empty_targets() {
    assert_eq!(
        extract_wikilinks("[[]] and [[|alias]] and [[ ]]"),
        [] as [nask_core::graph::Wikilink; 0]
    );
}

#[test]
fn trims_target_and_alias_whitespace() {
    assert_eq!(
        extract_wikilinks("[[ foo  |  Bar Baz ]]"),
        vec![Wikilink {
            target: "foo".to_string(),
            alias: Some("Bar Baz".to_string()),
            start: 0,
            end: 21,
        }]
    );
}

#[test]
fn empty_alias_is_none() {
    assert_eq!(
        extract_wikilinks("[[a|]]"),
        vec![Wikilink {
            target: "a".to_string(),
            alias: None,
            start: 0,
            end: 6,
        }]
    );
}

#[test]
fn unterminated_link_is_ignored() {
    assert_eq!(
        extract_wikilinks("text [[a]] and [[b"),
        vec![Wikilink {
            target: "a".to_string(),
            alias: None,
            start: 5,
            end: 10,
        }]
    );
}

#[test]
fn no_links_in_plain_text() {
    assert_eq!(
        extract_wikilinks("no links here: [x] and {y}"),
        [] as [nask_core::graph::Wikilink; 0]
    );
}

// ---------------------------------------------------------------------------
// build_graph + resolution
// ---------------------------------------------------------------------------

fn sample_files() -> Vec<(String, String)> {
    vec![
        (
            "docs/a.md".to_string(),
            "Link to [[b]] and [[c#section]].".to_string(),
        ),
        (
            "docs/b.md".to_string(),
            "Links [[docs/a]] and [[a.md]] and [[missing]].".to_string(),
        ),
        ("docs/sub/c.md".to_string(), "No links out.".to_string()),
        ("docs/iso.md".to_string(), "Totally isolated.".to_string()),
    ]
}

fn sample_graph() -> Graph {
    build_graph(&sample_files())
}

#[test]
fn build_graph_sorts_nodes_by_path() {
    let graph = sample_graph();
    let paths: Vec<&str> = graph.nodes().iter().map(|n| n.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["docs/a.md", "docs/b.md", "docs/iso.md", "docs/sub/c.md"]
    );
}

/// `nodes()` / `archived()` expose exactly the state built by the single
/// construction point (`assemble`, funnelled by `build_graph` and
/// `with_archived`); the private fields + `&[..]` (never `&mut [..]`)
/// return types type-enforce read-only, so the "single derivation point,
/// never desyncs" invariant for the derived `backlinks`/`index` mirrors
/// holds by construction — no in-place mutation path is reachable outside
/// `graph.rs`.
#[test]
fn nodes_and_archived_accessors_reflect_assemble_state() {
    let graph = build_graph(&sample_files()).with_archived(vec![ArchivedNode {
        id: "NASK-ab12cd".to_string(),
        path: "issues/.archive/closed.jsonl#NASK-ab12cd".to_string(),
        title: "Archived (archived)".to_string(),
        links: vec![],
        markdown_links: vec![],
        related_issues: vec![],
        supersedes: vec![],
        blocked_by: vec![],
        blocks: vec![],
    }]);
    // nodes() returns the path-sorted node set assembled from the input.
    let node_paths: Vec<&str> = graph
        .nodes()
        .iter()
        .map(|node| node.path.as_str())
        .collect();
    assert_eq!(
        node_paths,
        vec!["docs/a.md", "docs/b.md", "docs/iso.md", "docs/sub/c.md"],
        "the live-node accessor reflects the assemble-built, path-sorted set"
    );
    assert_eq!(
        graph.nodes().len(),
        4,
        "with_archived must not disturb the live-node set"
    );
    // archived() returns the attached archived node set, in attach order.
    assert_eq!(graph.archived().len(), 1);
    assert_eq!(
        graph.archived()[0].path,
        "issues/.archive/closed.jsonl#NASK-ab12cd"
    );
}

#[test]
fn build_graph_extracts_links_per_node() {
    let graph = sample_graph();
    let a = &graph.nodes()[0];
    assert_eq!(a.path, "docs/a.md");
    assert_eq!(
        a.links,
        vec![
            Wikilink {
                target: "b".to_string(),
                alias: None,
                start: 8,
                end: 13,
            },
            Wikilink {
                target: "c#section".to_string(),
                alias: None,
                start: 18,
                end: 31,
            },
        ]
    );
}

#[test]
fn resolves_stem_and_relative_path_targets() {
    // All of these resolve: stem match, relative-path match (with and without
    // .md), and #section / ^anchor suffix trimming.
    let targets = ["b", "docs/a", "a.md", "c#section", "c^anchor"];
    for target in targets {
        let files = vec![
            ("docs/a.md".to_string(), String::new()),
            ("docs/b.md".to_string(), String::new()),
            ("docs/sub/c.md".to_string(), format!("[[{target}]]")),
        ];
        let graph = build_graph(&files);
        assert!(
            graph.dangling().is_empty(),
            "target {target:?} should resolve, got dangling: {:?}",
            graph.dangling()
        );
    }
}

#[test]
fn reports_dangling_links_with_target_as_written() {
    let files = vec![(
        "docs/a.md".to_string(),
        "[[missing]] and [[nope#anchor]]".to_string(),
    )];
    let graph = build_graph(&files);
    assert_eq!(
        graph.dangling(),
        vec![
            ("docs/a.md".to_string(), "missing".to_string()),
            ("docs/a.md".to_string(), "nope#anchor".to_string()),
        ]
    );
}

#[test]
fn dedups_and_sorts_dangling_links() {
    let files = vec![
        ("docs/z.md".to_string(), "[[x]] twice [[x]]".to_string()),
        ("docs/a.md".to_string(), "[[x]]".to_string()),
    ];
    let graph = build_graph(&files);
    assert_eq!(
        graph.dangling(),
        vec![
            ("docs/a.md".to_string(), "x".to_string()),
            ("docs/z.md".to_string(), "x".to_string()),
        ]
    );
}

/// The integrity report and the dangling relation are the same reading of
/// the same destinations: a non-vault destination is absent from both, and
/// a registered destination resolves in both.
#[test]
fn integrity_and_dangling_agree_on_non_vault_and_registered_destinations() {
    let dir = temp_dir("integrity-register");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        dir.join("docs/a.md"),
        "---\nid: TEST-a00001\ntitle: A\n---\n\n# A\n\n\
         [esc](../../../crates/x.md) and [root](../README.md)\n",
    )
    .unwrap();
    fs::write(dir.join("README.md"), "# Front door\n").unwrap();

    // Unregistered: both out-of-root destinations are non-vault.
    let report = nask_core::graph::link_integrity(&vault, None).expect("integrity");
    assert!(
        report.entries.is_empty(),
        "non-vault destinations are not classified: {:?}",
        report.entries
    );
    let graph = build_vault_graph(&vault).unwrap();
    assert!(graph.dangling().is_empty(), "{:?}", graph.dangling());

    // Registered: the source-relative destination resolves in both.
    register_raw(&vault, "README.md");
    let report = nask_core::graph::link_integrity(&vault, None).expect("integrity");
    let root = entry_for(&report, "../README.md", "markdown_link");
    assert_eq!(
        root.status,
        nask_core::graph::LinkIntegrityStatus::Resolved,
        "{root:?}"
    );
    assert_eq!(root.resolved_to.as_deref(), Some("README.md"));
    assert_eq!(
        report.summary.unresolved, 0,
        "the escaping destination stays non-vault: {report:?}"
    );
    let graph = build_vault_graph(&vault).unwrap();
    assert!(graph.dangling().is_empty(), "{:?}", graph.dangling());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn dangling_relation_ignores_fragment_only_markdown_links() {
    // The overview's dangling relation agrees with the link-integrity
    // report: in-document anchors (`#section`) are not vault refs.
    let files = vec![(
        "docs/a.md".to_string(),
        "[here](#alpha) and [gone](docs/missing.md)\n".to_string(),
    )];
    let graph = build_graph(&files);
    assert_eq!(
        graph.dangling(),
        vec![("docs/a.md".to_string(), "docs/missing.md".to_string())],
        "fragment-only links are in-document anchors, not dangling vault refs"
    );
}

// ---------------------------------------------------------------------------
// backlinks
// ---------------------------------------------------------------------------

#[test]
fn computes_backlinks_sorted() {
    let graph = sample_graph();
    assert_eq!(graph.backlinks("docs/a.md"), vec!["docs/b.md"]);
    assert_eq!(graph.backlinks("docs/b.md"), vec!["docs/a.md"]);
    assert_eq!(graph.backlinks("docs/sub/c.md"), vec!["docs/a.md"]);
    assert_eq!(graph.backlinks("docs/iso.md"), Vec::<String>::new());
}

#[test]
fn backlinks_of_unknown_path_are_empty() {
    let graph = sample_graph();
    assert_eq!(graph.backlinks("docs/nowhere.md"), Vec::<String>::new());
}

#[test]
fn self_links_are_not_backlinks() {
    let files = vec![("docs/a.md".to_string(), "[[a]]".to_string())];
    let graph = build_graph(&files);
    assert_eq!(graph.backlinks("docs/a.md"), Vec::<String>::new());
}

// ---------------------------------------------------------------------------
// orphans
// ---------------------------------------------------------------------------

#[test]
fn detects_orphans() {
    let graph = sample_graph();
    assert_eq!(graph.orphans(), vec!["docs/iso.md"]);
}

#[test]
fn linked_nodes_are_not_orphans() {
    let files = vec![
        ("docs/a.md".to_string(), String::new()),
        ("docs/b.md".to_string(), "[[a]]".to_string()),
    ];
    let graph = build_graph(&files);
    // a.md has an inbound link, b.md has an outbound link — no orphans.
    assert_eq!(graph.orphans(), Vec::<String>::new());
}

// ---------------------------------------------------------------------------
// Orphan/backlink characterization. These seeded-graph snapshots pin the
// EXACT result set of orphans()/backlinks() across the edge cases —
// dangling edges, self-links, empty graphs, chains, markdown links, slug
// resolution — and stay byte-identical as the resolution strategy changes
// from the O(N²·L) scan to the O(N+E) backlink index.
// ---------------------------------------------------------------------------

#[test]
fn orphans_index_characterization_isolated_dangling_self_and_markdown() {
    // Fixtures asserting the exact orphan set and the exact backlink set
    // for the interesting nodes. Every case is chosen to break a naive
    // orphan heuristic (a node is an orphan only when it has NO outbound
    // link AND NO inbound link — dangling links, self-links, and
    // markdown links all count as "having a link").
    struct Case {
        name: &'static str,
        files: Vec<(String, String)>,
        orphans: Vec<String>,
    }
    let cases: Vec<Case> = vec![
        // Isolated nodes only: every one is an orphan, path-sorted.
        Case {
            name: "isolated",
            files: vec![
                ("docs/b.md".to_string(), String::new()),
                ("docs/a.md".to_string(), String::new()),
            ],
            orphans: vec!["docs/a.md".to_string(), "docs/b.md".to_string()],
        },
        // Dangling outbound links still count as "having a link" — not
        // orphans; only the truly isolated node is.
        Case {
            name: "dangling",
            files: vec![
                ("docs/a.md".to_string(), "[[missing]]".to_string()),
                ("docs/b.md".to_string(), "[label](nope.md)".to_string()),
                ("docs/c.md".to_string(), String::new()),
            ],
            orphans: vec!["docs/c.md".to_string()],
        },
        // Self-links only: a node that links only to itself is not an
        // orphan, and is never its own backlink.
        Case {
            name: "self",
            files: vec![("docs/a.md".to_string(), "[[a]]".to_string())],
            orphans: vec![],
        },
        // Mixed wikilink + markdown inbound/outbound: a.md is md-linked by
        // nothing and md-links b (the canonical same-directory form); b
        // receives an md inbound; c wikilinks a.
        Case {
            name: "md-mixed",
            files: vec![
                ("docs/a.md".to_string(), "[z](./b.md)".to_string()),
                ("docs/b.md".to_string(), String::new()),
                ("docs/c.md".to_string(), "[[docs/a.md]]".to_string()),
                ("docs/d.md".to_string(), String::new()),
            ],
            orphans: vec!["docs/d.md".to_string()],
        },
        // Self-link plus a real inbound: backlinks exclude the self-edge,
        // keep the other source; both nodes have a link so no orphans.
        Case {
            name: "self-plus-inbound",
            files: vec![
                ("docs/a.md".to_string(), "[[docs/a.md]] [[b]]".to_string()),
                ("docs/b.md".to_string(), String::new()),
            ],
            orphans: vec![],
        },
        // Deep chain a→b→c→d: every node has an outbound or inbound link
        // (never an orphan), until an isolated node joins.
        Case {
            name: "deep-chain",
            files: vec![
                ("docs/a.md".to_string(), "[[b]]".to_string()),
                ("docs/b.md".to_string(), "[[c]]".to_string()),
                ("docs/c.md".to_string(), "[[d]]".to_string()),
                ("docs/d.md".to_string(), String::new()),
                ("docs/x.md".to_string(), String::new()),
            ],
            orphans: vec!["docs/x.md".to_string()],
        },
    ];
    for case in cases {
        let graph = build_graph(&case.files);
        assert_eq!(
            graph.orphans(),
            case.orphans,
            "orphan set must be byte-identical after the index fix ({})",
            case.name
        );
    }

    // Backlink exactness on the mixed fixture (both link forms).
    let graph = build_graph(&[
        ("docs/a.md".to_string(), "[z](./b.md)".to_string()),
        ("docs/b.md".to_string(), String::new()),
        ("docs/c.md".to_string(), "[[docs/a.md]]".to_string()),
    ]);
    assert_eq!(graph.backlinks("docs/b.md"), vec!["docs/a.md".to_string()]);
    assert_eq!(graph.backlinks("docs/a.md"), vec!["docs/c.md".to_string()]);
    // Self-edge exclusion on the self-plus-inbound fixture.
    let graph = build_graph(&[
        ("docs/a.md".to_string(), "[[docs/a.md]] [[b]]".to_string()),
        ("docs/b.md".to_string(), String::new()),
    ]);
    assert_eq!(graph.backlinks("docs/a.md"), Vec::<String>::new());
    assert_eq!(graph.backlinks("docs/b.md"), vec!["docs/a.md".to_string()]);
}

#[test]
fn orphans_index_characterization_empty_is_no_orphans() {
    assert_eq!(build_graph(&[]).orphans(), Vec::<String>::new());
    let graph = build_graph(&[("docs/a.md".to_string(), "[[b]] and [[missing]]".to_string())]);
    // a.md has outbound links (one dangling) — not an orphan.
    assert_eq!(graph.orphans(), Vec::<String>::new());
}

#[test]
fn orphans_index_characterization_slug_resolution_counts_as_inbound() {
    // Slug resolution: `[[NASK-ab12cd]]` resolves to the slug
    // filename `NASK-ab12cd-fix-bug.md` via ID-prefix. The slug node has an
    // inbound link, so it is never an orphan; only the isolated node is.
    let graph = build_graph(&[
        (
            "issues/NASK-ab12cd-fix-bug.md".to_string(),
            "# Fix bug\n\nbody\n".to_string(),
        ),
        ("docs/a.md".to_string(), "[[NASK-ab12cd]]".to_string()),
        ("docs/iso.md".to_string(), String::new()),
    ]);
    assert_eq!(graph.orphans(), vec!["docs/iso.md".to_string()]);
    assert_eq!(
        graph.backlinks("issues/NASK-ab12cd-fix-bug.md"),
        vec!["docs/a.md".to_string()]
    );
}

#[test]
fn orphans_index_characterization_archived_backlink_rescues_orphan() {
    // A linkless live doc that a CLOSED-ARCHIVED issue links is not an
    // orphan (archived nodes' links count as backlinks — the "trash/closed
    // exclusions"). Deleted (trash) records are never
    // nodes and produce no rescue.
    let dir = temp_dir("orphan-char-archived");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let target = doc::create_doc(&vault, "doc", "Target Doc", Some("body")).unwrap();
    let target_rel = doc_relative(&vault, &target);
    let issue = create_and_close(
        &vault,
        "Links from archive",
        "See [[target-doc]] for details.",
    );
    let _ = issue;

    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        !graph.orphans().iter().any(|p| p == &target_rel),
        "a doc the closed archive links to is not an orphan: {:?}",
        graph.orphans()
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// dangling()/dangling_links() characterization. The seeded snapshots pin
// the EXACT dangling set across wikilink + markdown + archived +
// external-URL edge cases and stay byte-identical as the resolver moves
// from the O(E·N) scan to the O(N+E) index.
// ---------------------------------------------------------------------------

#[test]
fn dangling_index_characterization_seeded_sets_unchanged() {
    // Every dangling edge from the src: unresolved wikilink targets reported
    // as written, unresolved internal markdown URIs reported as written,
    // external URLs never dangling, resolved targets never dangling, and
    // archived-source dangling preserved. Sorted + deduplicated per source.
    let graph = build_graph(&[
        (
            "docs/a.md".to_string(),
            "[[missing]] and [[nope#anchor]]".to_string(),
        ),
        (
            "docs/b.md".to_string(),
            "[label](lost.md) and [web](https://example.com/x)".to_string(),
        ),
        ("docs/c.md".to_string(), "[[a]] and [[missing]]".to_string()),
        ("docs/d.md".to_string(), "# D\n\nbody\n".to_string()),
    ]);
    assert_eq!(
        graph.dangling(),
        vec![
            ("docs/a.md".to_string(), "missing".to_string()),
            ("docs/a.md".to_string(), "nope#anchor".to_string()),
            ("docs/b.md".to_string(), "lost.md".to_string()),
            ("docs/c.md".to_string(), "missing".to_string()),
        ],
        "dangling set must be byte-identical after the index fix"
    );
    // Per-path view: dangling_links for one node reports only its own
    // unresolved targets (md external excluded).
    assert_eq!(
        graph.dangling_links("docs/a.md"),
        vec!["missing".to_string(), "nope#anchor".to_string()]
    );
    assert_eq!(
        graph.dangling_links("docs/b.md"),
        vec!["lost.md".to_string()]
    );
    assert_eq!(graph.dangling_links("docs/d.md"), Vec::<String>::new());
    assert_eq!(
        graph.dangling_links("docs/nowhere.md"),
        Vec::<String>::new(),
        "unknown path has no links"
    );
}

#[test]
fn dangling_index_characterization_archived_sources_count() {
    // An archived issue whose body links an unknown target reports its own
    // dangling entry (source path is the archived pseudo-path).
    let graph = build_graph(&[]).with_archived(vec![ArchivedNode {
        id: "NASK-ab12cd".to_string(),
        path: "issues/.archive/closed.jsonl#NASK-ab12cd".to_string(),
        title: "Archived (archived)".to_string(),
        links: vec![Wikilink {
            target: "gone".to_string(),
            alias: None,
            start: 0,
            end: 6,
        }],
        markdown_links: vec![],
        related_issues: vec![],
        supersedes: vec![],
        blocked_by: vec![],
        blocks: vec![],
    }]);
    assert_eq!(
        graph.dangling(),
        vec![(
            "issues/.archive/closed.jsonl#NASK-ab12cd".to_string(),
            "gone".to_string()
        )]
    );
}

// ---------------------------------------------------------------------------
// titles + scan_vault
// ---------------------------------------------------------------------------

#[test]
fn extracts_title_from_frontmatter() {
    let files = vec![
        (
            "docs/with-title.md".to_string(),
            "---\ntitle: My Doc\n---\n\nBody.".to_string(),
        ),
        (
            "docs/without-title.md".to_string(),
            "---\nstatus: open\n---\n\n# Heading title\n\nBody.".to_string(),
        ),
        (
            "docs/no-frontmatter.md".to_string(),
            "Just a body.".to_string(),
        ),
    ];
    let graph = build_graph(&files);
    let by_path: Vec<&GraphNode> = graph.nodes().iter().collect();
    assert_eq!(by_path[0].path, "docs/no-frontmatter.md");
    // No frontmatter title → first H1, then the file stem — a graph label
    // is never empty (no spurious orphan).
    assert_eq!(by_path[0].title, Some("no-frontmatter".to_string()));
    assert_eq!(by_path[1].path, "docs/with-title.md");
    assert_eq!(by_path[1].title, Some("My Doc".to_string()));
    assert_eq!(by_path[2].path, "docs/without-title.md");
    assert_eq!(
        by_path[2].title,
        Some("Heading title".to_string()),
        "title-less frontmatter falls back to the first H1"
    );
}

/// Graph scan-time id/label extraction rides the canonical BOM/CRLF-aware
/// frontmatter splitter — a CRLF, BOM-prefixed, or `...`-closed file must
/// yield the same id/title as its LF twin.
#[test]
fn graph_labels_and_ids_survive_crlf_bom_and_dot_closed_frontmatter() {
    let files = vec![
        (
            "docs/crlf.md".to_string(),
            "---\r\nid: NASK-crlf01\r\ntitle: CRLF title\r\n---\r\n\r\nBody.\r\n".to_string(),
        ),
        (
            "docs/bom.md".to_string(),
            "\u{feff}---\nid: NASK-bom001\ntitle: BOM title\n---\n\nBody.\n".to_string(),
        ),
        (
            "docs/dots.md".to_string(),
            "---\nid: NASK-dots01\ntitle: Dots title\n...\n\nBody.\n".to_string(),
        ),
        (
            "docs/live.md".to_string(),
            "---\nid: NASK-live01\ntitle: Live title\n---\n\nBody.\n".to_string(),
        ),
    ];
    let graph = build_graph(&files);
    let by_path: std::collections::BTreeMap<&str, &GraphNode> = graph
        .nodes()
        .iter()
        .map(|node| (node.path.as_str(), node))
        .collect();
    for (path, id, title) in [
        ("docs/crlf.md", "NASK-crlf01", "CRLF title"),
        ("docs/bom.md", "NASK-bom001", "BOM title"),
        ("docs/dots.md", "NASK-dots01", "Dots title"),
        ("docs/live.md", "NASK-live01", "Live title"),
    ] {
        let node = by_path.get(path).expect("node present");
        assert_eq!(node.id.as_deref(), Some(id), "{path}: frontmatter id");
        assert_eq!(node.title.as_deref(), Some(title), "{path}: title");
    }
}

#[test]
fn scan_vault_walks_docs_and_issues() {
    let dir = temp_dir("scan");
    fs::create_dir_all(dir.join("docs/sub")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    fs::write(dir.join("docs/doc.md"), "# Doc").unwrap();
    fs::write(dir.join("docs/sub/deep.md"), "# Deep").unwrap();
    fs::write(dir.join("docs/skip.txt"), "not markdown").unwrap();
    fs::write(dir.join("docs/.hidden.md"), "hidden").unwrap();
    fs::write(dir.join("issues/NASK-ab12.md"), "# Issue").unwrap();

    let vault = plain_vault(&dir);
    let files = scan_vault(&vault).expect("scan should succeed");
    assert_eq!(
        files,
        vec![
            ("docs/doc.md".to_string(), "# Doc".to_string()),
            ("docs/sub/deep.md".to_string(), "# Deep".to_string()),
            ("issues/NASK-ab12.md".to_string(), "# Issue".to_string()),
        ]
    );
    fs::remove_dir_all(&dir).ok();
}

/// The scan follows the vault's `paths:` config. A custom layout's
/// configured trees are scanned (under their configured relative keys)
/// while decoy default `docs/` + `issues/` entries are never picked up —
/// the walk resolves through `Vault::docs_dir()` / `Vault::issues_dir()`,
/// one seam for both the content walk and the fingerprint.
#[test]
fn scan_vault_follows_configured_paths() {
    let dir = temp_dir("scan-paths");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::create_dir_all(dir.join("board/open")).unwrap();
    fs::write(dir.join("notes/a.md"), "# A").unwrap();
    fs::write(dir.join("board/open/T-1.md"), "# T").unwrap();
    // Decoys: a hardcoded `docs/`+`issues/` walk would return these and
    // silently miss the configured trees.
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    fs::write(dir.join("docs/decoy.md"), "# Decoy").unwrap();
    fs::write(dir.join("issues/decoy.md"), "# Decoy").unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let files = scan_vault(&vault).expect("scan should succeed");
    assert_eq!(
        files,
        vec![
            ("board/open/T-1.md".to_string(), "# T".to_string()),
            ("notes/a.md".to_string(), "# A".to_string()),
        ]
    );
    fs::remove_dir_all(&dir).ok();
}

/// The stat fingerprint resolves the same configured roots as the content
/// walk — the cached build on a custom layout sees the configured nodes
/// and resolves links between them, and the edit-ops link-target list
/// carries the configured keys.
#[test]
fn cached_graph_and_link_targets_follow_configured_paths() {
    let dir = temp_dir("scan-paths-cached");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::create_dir_all(dir.join("board/open")).unwrap();
    fs::write(dir.join("notes/a.md"), "# A\n\nsee [[NASK-ab12cd]]\n").unwrap();
    fs::write(
        dir.join("board/open/NASK-ab12cd-t.md"),
        "---\nid: NASK-ab12cd\nstatus: open\n---\n\n# T\n",
    )
    .unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let cached = build_vault_graph_cached(&vault).unwrap();
    let paths: Vec<&str> = cached
        .nodes()
        .iter()
        .map(|node| node.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec!["board/open/NASK-ab12cd-t.md", "notes/a.md"],
        "the cached graph scans the configured trees"
    );
    assert_eq!(
        cached.forward_links("notes/a.md"),
        vec!["board/open/NASK-ab12cd-t.md".to_string()],
        "links between configured trees resolve"
    );
    let targets = vault_link_targets(&vault).unwrap();
    assert_eq!(
        targets.paths,
        vec![
            "board/open/NASK-ab12cd-t.md".to_string(),
            "notes/a.md".to_string(),
        ]
    );
    assert!(
        targets
            .doc_ids
            .iter()
            .any(|(id, path)| id == "NASK-ab12cd" && path == "board/open/NASK-ab12cd-t.md"),
        "the doc id of a configured-tree node resolves: {:?}",
        targets.doc_ids
    );
    fs::remove_dir_all(&dir).ok();
}

/// Graph kind and overview counts are config-derived — a custom
/// `paths.issues` layout's nodes classify as issues (never docs) and count
/// as issues in the overview.
#[test]
fn custom_paths_kind_and_counts_are_config_derived() {
    let dir = temp_dir("scan-paths-kind");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::create_dir_all(dir.join("board/open")).unwrap();
    fs::write(
        dir.join("notes/a.md"),
        "---\nid: \"NASK-note01\"\ntype: \"doc\"\ntitle: \"A\"\ncreated: \"2026-09-14T00:00:00Z\"\nupdated: \"2026-09-14T00:00:00Z\"\n---\n\n# A\n\nsee [[NASK-ab12cd]]\n",
    )
    .unwrap();
    fs::write(
        dir.join("board/open/NASK-ab12cd-t.md"),
        "---\nid: NASK-ab12cd\ntitle: T\ntype: task\nstatus: open\npriority: PriorityUnassigned\ncreated_at: \"2026-09-14T00:00:00Z\"\nupdated_at: \"2026-09-14T00:00:00Z\"\n---\n\n# T\n",
    )
    .unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let cached = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(
        cached.node_kind_of("board/open/NASK-ab12cd-t.md"),
        "issue",
        "an issue node under the configured issues root classifies as issue"
    );
    assert_eq!(cached.node_kind_of("notes/a.md"), "doc");
    let result = cached
        .neighbors(
            "board/open/NASK-ab12cd-t.md",
            &TraversalOptions {
                depth: 1,
                edge: TraversalEdge::All,
                direction: TraversalDirection::Both,
            },
        )
        .expect("traversal resolves the configured issues root");
    assert_eq!(
        result.node.kind, "issue",
        "the traversal root kind is config-derived"
    );

    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert_eq!(overview.issues.total, 1, "configured-tree issues count");
    assert_eq!(
        overview.issues.by_status,
        vec![("open".to_string(), 1)],
        "configured-tree issue statuses count"
    );
    assert_eq!(overview.docs.total, 1, "configured-tree docs still count");
    fs::remove_dir_all(&dir).ok();
}

/// The scan seam re-validates the content roots, so a vault constructed
/// without discovery (or one whose env changed after discovery) can never
/// scan an unsound root configuration — root-as-docs rejects loudly
/// instead of producing leading-slash keys.
#[test]
fn scan_vault_rejects_a_root_resolving_docs_path() {
    let dir = temp_dir("scan-root-docs");
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault {
        root: dir.clone(),
        prefix: "NASK".to_string(),
        paths: PathsConfig {
            docs: Some(dir.clone()),
            issues: Some(dir.join("issues")),
        },
    };
    let error = scan_vault(&vault).expect_err("root-as-docs must reject at the scan seam");
    assert!(
        matches!(error, nask_core::graph::GraphError::Config(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("paths.docs"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

/// Edge: a configured path that exists but is a FILE (not a directory) is
/// skipped like an absent tree — never an error, never a panic, in both
/// the walk and the fingerprint.
#[test]
fn scan_vault_configured_file_path_yields_empty() {
    let dir = temp_dir("scan-paths-file");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(dir.join("not-a-dir"), "# just a file\n").unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: \"1\"\npaths:\n  docs: not-a-dir\n  issues: missing-dir\n",
    )
    .unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let files = scan_vault(&vault).expect("a file-shaped configured dir is not an error");
    assert!(files.is_empty(), "{files:?}");
    let cached = build_vault_graph_cached(&vault).expect("the fingerprint handles the edge layout");
    assert!(cached.nodes().is_empty(), "{:?}", cached.nodes());
    fs::remove_dir_all(&dir).ok();
}

/// A `paths:` dir outside the vault root (the shared issue-store pattern)
/// scans under its absolute-path key, and the cached build round-trips —
/// the alignment pass re-reads the external file through that key, so a
/// content change re-versions the vault.
#[test]
fn scan_and_cached_graph_support_external_absolute_paths() {
    let dir = temp_dir("scan-paths-abs");
    let ext_docs = temp_dir("scan-paths-abs-docs");
    let ext_issues = temp_dir("scan-paths-abs-issues");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        format!(
            "version: \"1\"\npaths:\n  docs: {}\n  issues: {}\n",
            ext_docs.display(),
            ext_issues.display()
        ),
    )
    .unwrap();
    fs::write(ext_docs.join("a.md"), "# A\n").unwrap();
    fs::create_dir_all(ext_issues.join("open")).unwrap();
    fs::write(ext_issues.join("open/T-1.md"), "# T\n").unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let files = scan_vault(&vault).expect("external trees are scanned");
    let keys: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(keys.iter().any(|key| key.ends_with("/a.md")), "{keys:?}");
    assert!(
        keys.iter().any(|key| key.ends_with("/open/T-1.md")),
        "{keys:?}"
    );

    let first = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(first.nodes().len(), 2);
    fs::write(ext_docs.join("a.md"), "# A\n\nbody changed\n").unwrap();
    let second = build_vault_graph_cached(&vault).unwrap();
    assert_ne!(
        first.staleness.version, second.staleness.version,
        "an external-tree change re-versions the vault"
    );
    assert_eq!(second.nodes().len(), 2);

    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&ext_docs).ok();
    fs::remove_dir_all(&ext_issues).ok();
}

#[test]
fn scan_vault_missing_dirs_yield_empty() {
    let dir = temp_dir("empty");
    let files = scan_vault(&plain_vault(&dir)).expect("no dirs is not an error");
    assert_eq!(files, [] as [(std::string::String, std::string::String); 0]);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn scan_vault_names_the_file_on_non_utf8_content_loudly() {
    // Undecodable content (binary or foreign-encoding imports) errors
    // loudly naming the file — the same loud contract the read surface's
    // SnapshotError::NotUtf8 gives the read view. A bare `io error: stream
    // did not contain valid UTF-8` shape leaves every graph consumer (doc
    // links, validate, lint, MCP links/toc) blind to WHICH file broke the
    // vault.
    let dir = temp_dir("scan-non-utf8");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(dir.join("docs/good.md"), "# Good").unwrap();
    let mut binary = Vec::new();
    binary.extend_from_slice(b"\x00\x01\x02\xff\xfe");
    fs::write(dir.join("docs/binary.md"), &binary).unwrap();

    let error = scan_vault(&plain_vault(&dir)).expect_err("non-UTF-8 content must error");
    let rendered = error.to_string();
    assert!(
        rendered.contains("docs/binary.md"),
        "the error must name the offending file: {rendered}"
    );
    assert!(
        rendered.contains("not valid UTF-8"),
        "the error must say why: {rendered}"
    );
    assert!(
        !rendered.contains('\u{0}') && !rendered.contains("stream did not contain"),
        "the raw bytes and the bare io shape stay out of the surface: {rendered}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// single-node views: forward links, dangling links, orphan-ness
// ---------------------------------------------------------------------------

#[test]
fn forward_links_resolve_dedupe_and_sort() {
    let graph = build_graph(&[
        (
            "docs/a.md".to_string(),
            "links [[b]] and [[b|alias]] and [[a]]\n".to_string(),
        ),
        ("docs/b.md".to_string(), "no links\n".to_string()),
        ("docs/c.md".to_string(), "also none\n".to_string()),
    ]);
    assert_eq!(
        graph.forward_links("docs/a.md"),
        vec!["docs/a.md".to_string(), "docs/b.md".to_string()],
        "resolved node paths, deduplicated and sorted"
    );
}

#[test]
fn forward_links_skip_unresolved_targets() {
    let graph = build_graph(&[
        (
            "docs/a.md".to_string(),
            "links [[ghost]] and [[b]]\n".to_string(),
        ),
        ("docs/b.md".to_string(), "plain\n".to_string()),
    ]);
    // Only the resolved link appears; the ghost is reported separately.
    assert_eq!(graph.forward_links("docs/a.md"), vec!["docs/b.md"]);
}

#[test]
fn dangling_links_reported_as_written_deduped_sorted() {
    let graph = build_graph(&[
        (
            "docs/a.md".to_string(),
            "links [[ghost]] and [[ghost#sec]] and [[real]]\n".to_string(),
        ),
        ("docs/real.md".to_string(), "plain\n".to_string()),
    ]);
    assert_eq!(
        graph.dangling_links("docs/a.md"),
        vec!["ghost".to_string(), "ghost#sec".to_string()],
        "targets as written, deduplicated and sorted"
    );
}

#[test]
fn is_orphan_true_only_when_no_links_either_direction() {
    // a: no links at all -> orphan. b: outbound -> not. c: inbound only
    // (from b) -> not. d: only dangling outbound -> not (it has links).
    let graph = build_graph(&[
        ("docs/a.md".to_string(), "plain\n".to_string()),
        ("docs/b.md".to_string(), "links [[c]]\n".to_string()),
        ("docs/c.md".to_string(), "plain\n".to_string()),
        ("docs/d.md".to_string(), "links [[ghost]]\n".to_string()),
    ]);
    assert!(graph.is_orphan("docs/a.md"));
    assert!(!graph.is_orphan("docs/b.md"));
    assert!(!graph.is_orphan("docs/c.md"));
    assert!(!graph.is_orphan("docs/d.md"));
}

// ---------------------------------------------------------------------------
// ADR policy: decisions live only as docs at
// `docs/adr/ADR-NNNN-<slug>.md`; issues link to the ADR with the full
// path form and the ADR links back with the issue id. Both directions
// must resolve — no dangling links.
// ---------------------------------------------------------------------------

#[test]
fn issue_adr_bidirectional_wikilinks_resolve() {
    let dir = temp_dir("issue-adr-links");
    let vault = Vault::init(&dir, "NASK").unwrap();

    // The issue links the decision with the full docs path form.
    let issue = issue::create_issue(
        &vault,
        "Track the decision",
        Some("Related decision: [[docs/adr/ADR-0001-my-decision]]"),
    )
    .unwrap();
    let issue_id = issue.id.clone();
    issue::write_issue(&vault, &issue).unwrap();

    // The ADR lands at docs/adr/ADR-0001-my-decision.md and links back
    // with the issue id as a wikilink — the `## Related` convention for
    // issue refs (compaction-stable: [[PREFIX-xxxx]] resolves live and
    // closed-archived issues).
    let adr = doc::create_doc(
        &vault,
        "adr",
        "My Decision",
        Some(format!("## Related\n\n- Related issues: [[{issue_id}]]\n").as_str()),
    )
    .unwrap();
    assert_eq!(
        adr.path,
        vault.docs_dir().join("adr").join("ADR-0001-my-decision.md")
    );

    let graph = build_graph(&scan_vault(&vault).unwrap());
    let adr_path = "docs/adr/ADR-0001-my-decision.md";
    // The issue filename is <ID>-<slug>.md
    let issue_stem = format!("{issue_id}-track-the-decision");
    let issue_path = format!("issues/open/{issue_stem}.md");

    // Issue -> ADR resolves (path form); ADR -> issue resolves (stem).
    assert_eq!(
        graph.forward_links(adr_path),
        vec![issue_path.clone()],
        "ADR must link to the issue"
    );
    assert_eq!(
        graph.forward_links(&issue_path),
        vec![adr_path.to_string()],
        "issue must link to the ADR"
    );
    assert_eq!(
        graph.backlinks(adr_path),
        vec![issue_path.clone()],
        "issue backlinks the ADR"
    );
    assert_eq!(
        graph.backlinks(&issue_path),
        vec![adr_path.to_string()],
        "ADR backlinks the issue"
    );
    assert!(
        graph.dangling_links(adr_path).is_empty(),
        "ADR links must resolve: {:?}",
        graph.dangling_links(adr_path)
    );
    assert!(
        graph.dangling_links(&issue_path).is_empty(),
        "issue links must resolve: {:?}",
        graph.dangling_links(&issue_path)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// target_resolves / Graph::resolves (shared by the link edit ops)
// ---------------------------------------------------------------------------

#[test]
fn target_resolves_exact_then_stem_with_fragments() {
    let nodes = [
        "docs/a/foo.md",
        "docs/b/foo.md",
        "docs/a/unique.md",
        "issues/TASK-1.md",
    ];
    // Exact vault-relative match (with or without the .md extension).
    assert!(target_resolves(nodes, "docs/a/foo"));
    assert!(target_resolves(nodes, "docs/a/foo.md"));
    // Fragments and anchors are stripped before matching.
    assert!(target_resolves(nodes, "docs/a/foo.md#section"));
    assert!(target_resolves(nodes, "docs/a/foo^anchor"));
    assert!(target_resolves(nodes, "issues/TASK-1"));
    // Stem fallback for a UNIQUE stem.
    assert!(target_resolves(nodes, "unique"));
    assert!(target_resolves(nodes, "TASK-1"));
    // A stem two nodes share binds nothing — the same rule the graph's
    // stem tier applies.
    assert!(!target_resolves(nodes, "foo"));
    // Misses: no exact path and no matching stem anywhere.
    assert!(!target_resolves(nodes, "docs/c/nope"));
    assert!(!target_resolves(nodes, "TASK-2"));
    assert!(!target_resolves(nodes, ""));
}

#[test]
fn graph_resolves_matches_resolution_semantics() {
    let graph = build_graph(&[
        ("docs/a/foo.md".to_string(), "plain\n".to_string()),
        ("docs/b/bar.md".to_string(), "plain\n".to_string()),
    ]);
    assert!(graph.resolves("docs/a/foo"));
    assert!(graph.resolves("foo"));
    assert!(!graph.resolves("nope"));
}

// ---------------------------------------------------------------------------
// Archive-aware resolution: closed-archived issues are graph nodes
// resolved by `[[PREFIX-xxxx]]`; deleted (trash) records are not nodes.
// Live nodes win over archived ids.
// ---------------------------------------------------------------------------

/// The vault-relative path of a doc created by `doc::create_doc`.
fn doc_relative(vault: &Vault, doc: &doc::Doc) -> String {
    doc.path
        .strip_prefix(&vault.root)
        .unwrap_or(&doc.path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Create an issue, close it through the canonical `read → close →
/// write_issue` flow (compaction moves the record to `closed.jsonl` and
/// removes the markdown file).
fn create_and_close(vault: &Vault, title: &str, body: &str) -> nask_core::issue::Issue {
    let mut issue = nask_core::issue::create_issue(vault, title, Some(body)).unwrap();
    nask_core::issue::write_issue(vault, &issue).unwrap();
    issue
        .close("resolved upstream", "2026-08-05T00:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(vault, &issue).unwrap();
    issue
}

#[test]
fn archived_issue_resolves_by_id_after_close() {
    let dir = temp_dir("archived-resolve");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = create_and_close(&vault, "Tracked thing", "body text");
    let id = issue.id;

    // A doc links the (now closed) issue with the wikilink form.
    let doc = doc::create_doc(
        &vault,
        "doc",
        "Linking Doc",
        Some(format!("## Related\n\n- Related issues: [[{id}]]\n").as_str()),
    )
    .unwrap();
    let doc_rel = doc_relative(&vault, &doc);
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{id}.md"))
            .exists(),
        "close must compact the issue file away"
    );

    let graph = build_vault_graph(&vault).unwrap();
    let archived_path = format!("issues/.archive/closed.jsonl#{id}");

    // The wikilink resolves to the archived node; the node carries the
    // (archived) marker and its title from the record.
    assert_eq!(
        graph.forward_links(&doc_rel),
        vec![archived_path.clone()],
        "doc must resolve the closed issue via the archive"
    );
    assert!(graph.resolves(&id), "archived id must resolve");
    assert_eq!(
        graph.backlinks(&archived_path),
        vec![doc_rel],
        "the archived node must appear in backlinks"
    );
    let node = graph
        .archived()
        .iter()
        .find(|node| node.id == id)
        .expect("archived node");
    assert_eq!(node.title, "Tracked thing (archived)");
    assert!(node.path.starts_with("issues/.archive/closed.jsonl#"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn archived_issue_body_links_surface_as_backlinks() {
    let dir = temp_dir("archived-backlink");
    let vault = Vault::init(&dir, "NASK").unwrap();
    // A live doc the archived issue will link to.
    let target = doc::create_doc(&vault, "doc", "Target Doc", Some("body")).unwrap();
    let target_rel = doc_relative(&vault, &target);

    // The issue body links the doc; after close, the archived record's
    // wikilinks must still resolve (extracted from the archived body).
    let issue = create_and_close(
        &vault,
        "Links from archive",
        "See [[target-doc]] for details.",
    );
    let graph = build_vault_graph(&vault).unwrap();
    let archived_path = format!("issues/.archive/closed.jsonl#{}", issue.id);

    assert_eq!(
        graph.backlinks(&target_rel),
        vec![archived_path.clone()],
        "the archived issue's wikilink must backlink the live doc"
    );
    assert!(
        graph.dangling_links(&archived_path).is_empty(),
        "the archived body link resolves: {:?}",
        graph.dangling_links(&archived_path)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn deleted_issue_is_not_a_graph_node() {
    let dir = temp_dir("deleted-no-node");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = nask_core::issue::create_issue(&vault, "Doomed", Some("body")).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();

    let doc = doc::create_doc(
        &vault,
        "doc",
        "Linking Doc",
        Some(format!("## Related\n\n- Related issues: [[{}]]\n", issue.id).as_str()),
    )
    .unwrap();
    let doc_rel = doc_relative(&vault, &doc);

    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        graph.archived().is_empty(),
        "deleted records are not graph nodes"
    );
    assert!(!graph.resolves(&issue.id));
    assert_eq!(
        graph.dangling_links(&doc_rel),
        vec![issue.id],
        "refs to deleted issues dangle"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn live_node_wins_over_archived_id() {
    let dir = temp_dir("live-wins");
    let vault = Vault::init(&dir, "NASK").unwrap();

    // Handcraft the ambiguity: a live doc whose stem equals an archived
    // issue id. Resolution must prefer the live node (exact path, then
    // stem) before the archived-by-id fallback.
    fs::create_dir_all(vault.issues_dir().join(".archive")).expect("archive dir");
    fs::write(
        vault.issues_dir().join(".archive").join("closed.jsonl"),
        r#"{"id":"NASK-zzzz","title":"Archived Twin","type":"task","status":"closed","priority":"PriorityUnassigned","labels":[],"parent":null,"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T00:00:00Z","content_hash":"","body":"","history":[]}"#,
    )
    .expect("archive record");
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");
    fs::write(
        vault.docs_dir().join("NASK-zzzz.md"),
        "---\ntype: doc\ntitle: Live Twin\n---\n\n# Live Twin\n",
    )
    .expect("live doc");

    let linker = doc::create_doc(
        &vault,
        "doc",
        "Linker",
        Some("## Related\n\n- Related issues: [[NASK-zzzz]]\n"),
    )
    .unwrap();
    let linker_rel = doc_relative(&vault, &linker);

    let graph = build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.forward_links(&linker_rel),
        vec!["docs/NASK-zzzz.md".to_string()],
        "live nodes resolve before archived ids"
    );
    assert_eq!(graph.archived().len(), 1, "the archived record is a node");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Standard markdown links in the graph (P1a)
// ---------------------------------------------------------------------------

#[test]
fn markdown_link_backlinks_are_resolved() {
    let dir = temp_dir("mdlinks");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(&vault, "doc", "Target", Some("# Target\n")).unwrap();
    doc::create_doc(
        &vault,
        "doc",
        "Source",
        Some("# Source\n\nSee [the target](./target.md) for details.\n"),
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();

    let source = graph
        .nodes()
        .iter()
        .find(|n| n.path.contains("source"))
        .unwrap();
    // Source should have a markdown link extracted.
    assert!(
        !source.markdown_links.is_empty(),
        "expected markdown links in source node"
    );
    assert_eq!(source.markdown_links[0].uri, "./target.md");

    let target = graph
        .nodes()
        .iter()
        .find(|n| n.path.contains("target"))
        .unwrap();
    let backlinks = graph.backlinks(&target.path);
    assert!(
        backlinks.contains(&source.path),
        "target.md should be backlinked from source.md via markdown link, got: {backlinks:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn markdown_root_form_no_longer_resolves() {
    // The vault-root form (`docs/target.md`) written from a file under
    // `docs/` names `docs/docs/target.md` relative to its containing file.
    // Strict source-relative resolution must not resolve it: no forward
    // link, no backlink (a fallback would mask the miss).
    let dir = temp_dir("mdroot");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(&vault, "doc", "Target", Some("# Target\n")).unwrap();
    doc::create_doc(
        &vault,
        "doc",
        "Source",
        Some("# Source\n\nSee [the target](docs/target.md) for details.\n"),
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();

    let source = graph
        .nodes()
        .iter()
        .find(|n| n.path.contains("source"))
        .unwrap();
    let target = graph
        .nodes()
        .iter()
        .find(|n| n.path.contains("target"))
        .unwrap();
    assert!(
        !graph.backlinks(&target.path).contains(&source.path),
        "the vault-root form must not backlink its target: {:?}",
        graph.backlinks(&target.path)
    );
    // The dangling surface is authoritative: the destination did NOT
    // resolve (reported as written; the written form coincides with the
    // target path string here, so this is the discriminating assertion).
    assert_eq!(
        graph.dangling_links(&source.path),
        vec!["docs/target.md"],
        "the vault-root form does not resolve relative to the source"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn markdown_sibling_dot_and_fragment_forms_resolve_source_relative() {
    // A three-level fixture (the root form and the same-directory form are
    // indistinguishable at the vault root): a sibling, a bare same-directory
    // name, an ascending sibling with a fragment, and a deep `..` target all
    // resolve exactly relative to the containing file.
    let dir = temp_dir("mdrelative");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs/research/tooling")).unwrap();
    fs::create_dir_all(dir.join("docs/adr")).unwrap();
    for (index, (path, body)) in [
        ("docs/research/tooling/sibling.md", "# Sibling\n"),
        ("docs/research/parent.md", "# Parent\n"),
        ("docs/adr/Target.md", "# Target\n"),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(
            dir.join(path),
            format!("---\nid: TEST-fixture{index}\ntitle: Fixture\n---\n\n{body}"),
        )
        .unwrap();
    }
    fs::write(
        dir.join("docs/research/tooling/source.md"),
        "---\nid: TEST-source\ntitle: Source\n---\n\n# Source\n\n\
         [a](./sibling.md) [b](sibling.md) [c](../parent.md#frag) [d](../../adr/Target.md)\n",
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();

    let source = graph
        .nodes()
        .iter()
        .find(|n| n.path.ends_with("tooling/source.md"))
        .unwrap();
    let forward = graph.forward_links(&source.path);
    for expected in [
        "docs/research/tooling/sibling.md",
        "docs/research/parent.md",
        "docs/adr/Target.md",
    ] {
        assert!(
            forward.contains(&expected.to_string()),
            "{expected} must resolve source-relative: {forward:?}"
        );
    }
    for written in [
        "./sibling.md",
        "sibling.md",
        "../parent.md#frag",
        "../../adr/Target.md",
    ] {
        assert!(
            !forward.contains(&written.to_string()),
            "a resolved destination never appears in its written form: {forward:?}"
        );
    }
    // Backlinks land on the resolved targets, not on the written form.
    assert!(
        graph
            .backlinks("docs/adr/Target.md")
            .contains(&source.path.clone())
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn markdown_escaping_destination_is_not_a_vault_link() {
    // `../../../crates/x.md` from a three-level-deep doc normalises to
    // `crates/x.md` — outside the content roots and outside the register,
    // so it is not a vault link: the graph reports it as neither resolved
    // nor dangling, matching the lint's silent non-vault classification for
    // the same destination.
    let dir = temp_dir("mdescape");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs/research/projects")).unwrap();
    fs::write(
        dir.join("docs/research/projects/source.md"),
        "---\nid: TEST-escape\ntitle: Source\n---\n\n# Source\n\n[esc](../../../crates/x.md)\n",
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();

    let source = graph
        .nodes()
        .iter()
        .find(|n| n.path.ends_with("projects/source.md"))
        .unwrap();
    assert_eq!(
        graph.dangling_links(&source.path),
        Vec::<String>::new(),
        "a non-vault destination is never a dangling vault link"
    );
    assert!(
        graph.dangling().is_empty(),
        "the whole-vault dangling relation agrees: {:?}",
        graph.dangling()
    );
    assert!(
        !graph
            .forward_links(&source.path)
            .iter()
            .any(|p| p.starts_with("docs/") || p.starts_with("issues/")),
        "no vault node path is produced from an escaping destination: {:?}",
        graph.forward_links(&source.path)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn markdown_stem_fallback_is_gone() {
    // A markdown destination that resolves only by file stem (an `.md` path
    // from another directory) does not resolve: strict resolution is
    // path-relative. Wikilink stem resolution stays unchanged (below).
    let dir = temp_dir("mdstem");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(&vault, "doc", "Target", Some("# Target\n")).unwrap();
    fs::create_dir_all(dir.join("docs/research")).unwrap();
    fs::write(
        dir.join("docs/research/source.md"),
        "---\nid: TEST-stem\ntitle: Source\n---\n\n# Source\n\n[the target](target.md)\n",
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();

    let source = graph
        .nodes()
        .iter()
        .find(|n| n.path.ends_with("research/source.md"))
        .unwrap();
    let target = graph
        .nodes()
        .iter()
        .find(|n| n.path.ends_with("target.md"))
        .unwrap();
    assert!(
        !graph.forward_links(&source.path).contains(&target.path),
        "the bare-stem markdown form must not resolve: {:?}",
        graph.forward_links(&source.path)
    );
    assert!(
        !graph.backlinks(&target.path).contains(&source.path),
        "the bare-stem markdown form must not backlink: {:?}",
        graph.backlinks(&target.path)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn wikilink_stem_resolution_is_unchanged() {
    // `[[...]]` keeps id, stem, prefix, and suffix semantics.
    let dir = temp_dir("wikistem");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(&vault, "doc", "Target", Some("# Target\n")).unwrap();
    fs::create_dir_all(dir.join("docs/research")).unwrap();
    fs::write(
        dir.join("docs/research/source.md"),
        "---\nid: TEST-wiki\ntitle: Source\n---\n\n# Source\n\n[[target]]\n",
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();

    let source = graph
        .nodes()
        .iter()
        .find(|n| n.path.ends_with("research/source.md"))
        .unwrap();
    let target = graph
        .nodes()
        .iter()
        .find(|n| n.path.ends_with("target.md"))
        .unwrap();
    assert!(
        graph.forward_links(&source.path).contains(&target.path),
        "wikilink stem resolution must stay: {:?}",
        graph.forward_links(&source.path)
    );
    assert!(
        graph.backlinks(&target.path).contains(&source.path),
        "wikilink backlinks must stay: {:?}",
        graph.backlinks(&target.path)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn external_url_not_dangling() {
    let body = "see [example](https://example.com) here";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert!(is_external_url(&links[0].uri));
}

#[test]
fn markdown_links_appear_in_orphan_detection() {
    let dir = temp_dir("mdorphan");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(
        &vault,
        "doc",
        "Linked",
        Some("# Linked\n\nSee [ref](docs/other.md).\n"),
    )
    .unwrap();
    // other.md doesn't exist, so "linked" has a markdown link but no
    // backlinks — it is NOT an orphan (it has outbound links).
    let graph = build_vault_graph(&vault).unwrap();
    let linked = graph
        .nodes()
        .iter()
        .find(|n| n.path.contains("linked"))
        .unwrap();
    assert!(!graph.is_orphan(&linked.path));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn archived_node_markdown_links_are_extracted() {
    let dir = temp_dir("mdarchived");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(&vault, "doc", "Target", Some("# Target\n")).unwrap();
    let mut issue = issue::create_issue(&vault, "Ref issue", None).unwrap();
    // Write a closed issue with a markdown link and a wikilink in its body.
    // The markdown link is strict source-relative: the archived record's
    // display source (`<issues-root>/.archive/closed.jsonl#<id>`) makes the
    // vault-root form non-resolving, so only the wikilink backlinks.
    issue.body = "See [the target](docs/target.md) and [[target]].".to_string();
    issue::write_issue(&vault, &issue).unwrap();
    issue.close("done", "2026-08-05T00:00:00Z", false).unwrap();
    issue::write_issue(&vault, &issue).unwrap();
    let graph = build_vault_graph(&vault).unwrap();
    let archived = graph
        .archived()
        .iter()
        .find(|node| node.id == issue.id)
        .expect("hydrated archived node");
    assert!(
        !archived.markdown_links.is_empty(),
        "archived markdown links are still extracted"
    );
    let target = graph
        .nodes()
        .iter()
        .find(|n| n.path.contains("target"))
        .unwrap();
    let backlinks = graph.backlinks(&target.path);
    assert!(
        backlinks.iter().any(|b| b.contains("closed.jsonl")),
        "archived node with a wikilink should backlink target, got: {backlinks:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Doc-ID resolution: a doc's frontmatter `id` resolves to its node for
// both link forms, mirroring issue-ID resolution.
// ---------------------------------------------------------------------------

#[test]
fn doc_frontmatter_id_resolves_to_its_node() {
    let files = vec![
        (
            "docs/my-note.md".to_string(),
            "---\nid: NASK-x1y2z3\ntitle: My note\n---\n\nBody.".to_string(),
        ),
        (
            "docs/other.md".to_string(),
            "Ref [[NASK-x1y2z3]].".to_string(),
        ),
    ];
    let graph = build_graph(&files);
    assert_eq!(
        graph.forward_links("docs/other.md"),
        vec!["docs/my-note.md".to_string()],
        "a wikilink targeting the doc's frontmatter id must resolve to the doc"
    );
    assert!(
        graph.resolves("NASK-x1y2z3"),
        "the resolves() predicate must be id-aware too"
    );
}

#[test]
fn doc_frontmatter_id_resolves_for_wikilinks_and_never_for_markdown_links() {
    // A doc's frontmatter `id` is a wikilink target; a markdown
    // destination is a source-relative PATH, so the bare-id form is not a
    // vault link and never resolves.
    let files = vec![
        (
            "docs/my-note.md".to_string(),
            "---\nid: NASK-x1y2z3\ntitle: My note\n---\n\nBody.".to_string(),
        ),
        (
            "docs/other.md".to_string(),
            "Wiki [[NASK-x1y2z3]] and md [note](NASK-x1y2z3).".to_string(),
        ),
    ];
    let graph = build_graph(&files);
    assert!(
        graph
            .forward_links("docs/other.md")
            .contains(&"docs/my-note.md".to_string()),
        "the wikilink by doc id resolves: {:?}",
        graph.forward_links("docs/other.md")
    );
    assert_eq!(
        graph.resolve_md_uri("docs/other.md", "NASK-x1y2z3"),
        None,
        "the markdown destination does not resolve by doc id (path-only)"
    );
    assert_eq!(
        graph.dangling_links("docs/other.md"),
        Vec::<String>::new(),
        "a non-`.md` destination is not a vault link, so the graph does not          call it dangling — the lint is silent for the same reading"
    );
}

#[test]
fn vault_link_targets_collects_frontmatter_ids() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-graph-docids-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    std::fs::write(
        vault.docs_dir().join("my-note.md"),
        "---\nid: NASK-x1y2z3\ntitle: My note\n---\n\nBody.\n",
    )
    .unwrap();
    let lists = vault_link_targets(&vault).unwrap();
    assert!(
        lists
            .doc_ids
            .iter()
            .any(|(id, path)| id == "NASK-x1y2z3" && path == "docs/my-note.md"),
        "expected the (id, path) pair for the doc, got {:?}",
        lists.doc_ids
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn wikilink_add_tool_resolves_a_doc_id_end_to_end() {
    // The full tool path: element_ops::link_targets must feed the
    // frontmatter ids into the edit-op validation.
    let dir =
        nask_core::test_support::scratch_path(format!("nask-graph-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    let note = doc::create_doc(&vault, "doc", "My note", None).unwrap();
    let editor = doc::create_doc(&vault, "doc", "Editor", None).unwrap();
    let note_id = note
        .doc
        .frontmatter
        .as_ref()
        .and_then(|fm| fm.get(serde_yaml::Value::String("id".to_string())))
        .and_then(serde_yaml::Value::as_str)
        .expect("doc id")
        .to_string();

    let op =
        nask_core::element_ops::ElementOp::WikilinkAdd(nask_core::element_ops::WikilinkAddOp {
            target: note_id.clone(),
            alias: None,
            path: vec!["Editor".to_string(), "Related".to_string()],
        });
    let outcome = nask_core::unified::edit_elements(
        &vault,
        &editor.path.display().to_string(),
        &editor.version(),
        &[op],
        false,
        false,
    )
    .unwrap_or_else(|error| panic!("doc id wikilink must resolve end to end: {error}"));
    assert!(outcome.result.changed, "the link must be written");
    let text = std::fs::read_to_string(&editor.path).unwrap();
    assert!(
        text.contains(&format!("[[{note_id}]]")),
        "the doc-id wikilink must be written: {text}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Versioned + incrementally cacheable build_vault_graph
// ---------------------------------------------------------------------------

use nask_core::graph::{
    GRAPH_BUILD_COUNTS, StalePolicy, graph_cache_builds, graph_read_probe, refresh_vault_graph,
};
use nask_core::vault::VaultError;

fn graph_builds(root: &Path) -> u64 {
    graph_cache_builds(root)
}

fn scratch_vault(name: &str) -> nask_core::vault::Vault {
    let dir = temp_dir(name);
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(vault.root.join("docs")).unwrap();
    vault
}

fn policy_vault(name: &str, policy: &str) -> nask_core::vault::Vault {
    let dir = temp_dir(name);
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        format!("version: 1\nprefix: TEST\ngraph:\n  stale_policy: {policy}\n"),
    )
    .unwrap();
    fs::create_dir_all(dir.join("docs")).unwrap();
    vault
}

#[test]
fn cached_graph_hits_cache_when_vault_unchanged() {
    let vault = scratch_vault("cache-hit");
    fs::write(vault.root.join("docs").join("a.md"), "# A\nlinks [[b]]\n").unwrap();
    fs::write(vault.root.join("docs").join("b.md"), "# B\n").unwrap();

    let first = build_vault_graph_cached(&vault).unwrap();
    let builds_after_first = graph_builds(&vault.root);
    assert_eq!(builds_after_first, 1, "the first call builds exactly once");

    let second = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(
        graph_builds(&vault.root),
        1,
        "an unchanged vault must not rebuild"
    );
    assert_eq!(*second, *first, "cached and rebuilt graphs are identical");
    assert!(
        !second.staleness.stale,
        "a fingerprint-verified hit is fresh"
    );
    assert_eq!(second.staleness.built_at, first.staleness.built_at);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_invalidates_on_add_modify_delete_rename() {
    let vault = scratch_vault("cache-invalidate");
    let docs = vault.root.join("docs");

    fs::write(docs.join("a.md"), "# A\n").unwrap();
    let initial = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(initial.nodes().len(), 1);

    // ADD: a new file appears on the next call without a manual reset.
    fs::write(docs.join("b.md"), "# B\n[[a]]\n").unwrap();
    let after_add = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(
        after_add.nodes().len(),
        2,
        "a file add must invalidate the cache"
    );
    assert!(!after_add.staleness.stale);

    // MODIFY: content (and the links it carries) updates.
    fs::write(docs.join("a.md"), "# A-renamed-title\n[[b]] [[ghost]]\n").unwrap();
    let after_modify = build_vault_graph_cached(&vault).unwrap();
    let node_a = after_modify
        .nodes()
        .iter()
        .find(|node| node.path == "docs/a.md")
        .unwrap();
    assert_eq!(node_a.title.as_deref(), Some("A-renamed-title"));
    assert_eq!(
        after_modify.dangling_links("docs/a.md"),
        vec!["ghost".to_string()],
        "a content edit must be reflected (dangling [[ghost]] appears)"
    );

    // RENAME: the node moves (dir mtime + path set change).
    fs::rename(docs.join("b.md"), docs.join("c.md")).unwrap();
    let after_rename = build_vault_graph_cached(&vault).unwrap();
    assert!(
        after_rename
            .nodes()
            .iter()
            .any(|node| node.path == "docs/c.md"),
        "the renamed node must appear: {:?}",
        after_rename
            .nodes()
            .iter()
            .map(|n| &n.path)
            .collect::<Vec<_>>()
    );
    assert!(
        !after_rename
            .nodes()
            .iter()
            .any(|node| node.path == "docs/b.md")
    );

    // DELETE: the node leaves.
    fs::remove_file(docs.join("c.md")).unwrap();
    let after_delete = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(
        after_delete.nodes().len(),
        1,
        "a file delete must invalidate the cache"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_rebuilds_when_archive_grows() {
    let vault = scratch_vault("cache-archive");
    fs::write(
        vault.root.join("docs").join("a.md"),
        "# A\n[[TEST-ab12cd]]\n",
    )
    .unwrap();
    let before = build_vault_graph_cached(&vault).unwrap();
    assert!(
        !before
            .archived()
            .iter()
            .any(|node| node.id == "TEST-ab12cd"),
        "no archived node before the close"
    );

    // Close an issue: the record lands in issues/.archive/closed.jsonl
    // (the canonical read → close → write_issue flow).
    let mut closed = nask_core::issue::create_issue(&vault, "Closed bug", Some("body")).unwrap();
    nask_core::issue::write_issue(&vault, &closed).unwrap();
    closed
        .close("done", "2026-08-05T00:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(&vault, &closed).unwrap();

    let after = build_vault_graph_cached(&vault).unwrap();
    assert!(
        after.archived().iter().any(|node| node.id == closed.id),
        "an archive append must invalidate the cache and hydrate the node"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Alignment economy: after a full build, a mutation re-reads exactly
/// the changed file (the LARGER `T_align = O(|Δ|)` promise: "only the
/// changed files are re-parsed and re-linked", arXiv:2605.16352
/// §4.4/Eq.15) — never the whole vault. The thread-local read probe
/// counts per-file content reads on the graph path; a rebuild-on-change
/// path would re-read every file on any mutation.
#[test]
fn cached_graph_realign_reparses_only_the_changed_file() {
    let vault = scratch_vault("align-reparse-one");
    let docs = vault.root.join("docs");
    for index in 0..6 {
        fs::write(
            docs.join(format!("n{index}.md")),
            format!("# N{index}\n[[n{}]]\n", (index + 1) % 6),
        )
        .unwrap();
    }
    let before_build = graph_read_probe::count();
    let first = build_vault_graph_cached(&vault).unwrap();
    let first_reads = graph_read_probe::count() - before_build;
    assert_eq!(first_reads, 6, "the full build reads all six files");
    assert_eq!(first.nodes().len(), 6);

    // Mutate ONE file: the alignment re-reads exactly that file.
    fs::write(docs.join("n3.md"), "# N3 edited\n[[n0]]\n").unwrap();
    let before_align = graph_read_probe::count();
    let after = build_vault_graph_cached(&vault).unwrap();
    let align_reads = graph_read_probe::count() - before_align;
    assert_eq!(
        align_reads, 1,
        "the alignment re-reads only the changed file, not all six"
    );
    let node = after
        .nodes()
        .iter()
        .find(|n| n.path == "docs/n3.md")
        .expect("n3 node present");
    assert_eq!(node.title.as_deref(), Some("N3 edited"));
    fs::remove_dir_all(&vault.root).ok();
}

/// Output identity: after a run of add/modify/rename/delete mutations,
/// the aligned cache's graph is structurally identical to a fresh full
/// rebuild (nodes + archived), so the incremental recovery can never
/// diverge from the full build contract.
#[test]
fn cached_graph_incremental_matches_full_rebuild() {
    let vault = scratch_vault("align-identity");
    let docs = vault.root.join("docs");
    fs::write(docs.join("a.md"), "# A\n[[b]]\n").unwrap();
    fs::write(docs.join("b.md"), "# B\n[[c]]\n").unwrap();
    fs::write(docs.join("c.md"), "# C\n[[a]]\n").unwrap();
    build_vault_graph_cached(&vault).unwrap();

    // ADD, MODIFY, RENAME, DELETE across several alignments.
    fs::write(docs.join("d.md"), "# D\n[[a]]\n").unwrap();
    build_vault_graph_cached(&vault).unwrap();
    fs::write(docs.join("b.md"), "# B edited\n[[d]]\n").unwrap();
    build_vault_graph_cached(&vault).unwrap();
    fs::rename(docs.join("c.md"), docs.join("c2.md")).unwrap();
    build_vault_graph_cached(&vault).unwrap();
    fs::remove_file(docs.join("d.md")).unwrap();
    let incremental = build_vault_graph_cached(&vault).unwrap();

    let fresh = build_vault_graph(&vault).unwrap();
    assert_eq!(
        incremental.nodes(),
        fresh.nodes(),
        "incremental and full node sets are identical"
    );
    assert_eq!(
        incremental.archived(),
        fresh.archived(),
        "incremental and full archived sets are identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Per-file resumability: a changed file that turns non-UTF-8 errors
/// loudly naming it while the cached cells for every other file survive,
/// so recovery re-reads only the still-changed set — never a whole-vault
/// redo. After the corrupt file is removed, the next alignment heals to
/// the full-build contract.
#[test]
fn cached_graph_non_utf8_changed_file_errors_loudly_and_recovers_per_file() {
    let vault = scratch_vault("align-non-utf8");
    let docs = vault.root.join("docs");
    fs::write(docs.join("a.md"), "# A\n").unwrap();
    fs::write(docs.join("b.md"), "# B\n").unwrap();
    build_vault_graph_cached(&vault).unwrap();

    fs::write(docs.join("b.md"), b"\x00\x01\x02\xff").unwrap();
    let error = build_vault_graph_cached(&vault).expect_err("non-UTF-8 must error");
    assert!(
        error.to_string().contains("docs/b.md"),
        "the error names the offending file: {error}"
    );

    // Removing the corrupt file heals on the next alignment (the old
    // cell is dropped, a.md is carried forward, nothing else re-read).
    fs::remove_file(docs.join("b.md")).unwrap();
    let healed = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(healed.nodes().len(), 1, "the corrupt node leaves the graph");
    let fresh = build_vault_graph(&vault).unwrap();
    assert_eq!(
        healed.nodes(),
        fresh.nodes(),
        "the healed graph matches a full rebuild"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Rewound-mtime closure: a content change that keeps the SAME size +
/// mtime (a `git checkout`/`tar -x` restore rewinds file mtimes) is
/// invisible to a per-file (size,mtime) diff, so the alignment falls
/// back to the directory-mtime signal (the `SourceSnapshot` discipline)
/// and re-verifies the affected subtree.
#[test]
fn cached_graph_aligns_rewound_subtree_on_dir_mtime_bump() {
    let vault = scratch_vault("align-rewind");
    let docs = vault.root.join("docs");
    let path = docs.join("a.md");
    fs::write(&path, "# Filler\n\nsee [[b]]\n").unwrap();
    let first = build_vault_graph_cached(&vault).unwrap();
    assert!(
        first
            .nodes()
            .iter()
            .find(|n| n.path == "docs/a.md")
            .is_some_and(|n| n.links.iter().any(|l| l.target == "b")),
        "a.md links [[b]] in the first build"
    );
    let original_mtime = fs::metadata(&path).unwrap().modified().unwrap();

    // Rewrite with an equal byte count, restoring the original mtime so
    // the per-file diff sees NO change...
    fs::write(&path, "# Filler\n\nsee [[c]]\n").unwrap();
    fs::File::open(&path)
        .and_then(|file| file.set_times(std::fs::FileTimes::new().set_modified(original_mtime)))
        .expect("restore a.md mtime");
    // ...and bump the parent directory mtime (the rewind signal a
    // `git checkout` restore would also produce).
    fs::File::open(&docs)
        .and_then(|dir| {
            dir.set_times(
                std::fs::FileTimes::new()
                    .set_modified(original_mtime + std::time::Duration::from_secs(5)),
            )
        })
        .expect("bump docs/ dir mtime");

    let after = build_vault_graph_cached(&vault).unwrap();
    let node = after
        .nodes()
        .iter()
        .find(|n| n.path == "docs/a.md")
        .expect("a.md node present");
    assert!(
        node.links.iter().any(|l| l.target == "c"),
        "the rewound edit is visible: a.md now links [[c]]"
    );
    assert!(
        !node.links.iter().any(|l| l.target == "b"),
        "the stale [[b]] link is gone"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_carries_built_at_and_fresh_staleness() {
    let vault = scratch_vault("cache-meta");
    fs::write(vault.root.join("docs").join("a.md"), "# A\n").unwrap();
    let cached = build_vault_graph_cached(&vault).unwrap();
    let info = &cached.staleness;

    // built_at: RFC3339 UTC with the Z suffix (the issue.rs convention).
    chrono::DateTime::parse_from_rfc3339(&info.built_at)
        .unwrap_or_else(|error| panic!("built_at must be RFC3339: {error}"));
    assert!(
        info.built_at.ends_with('Z'),
        "UTC Z suffix: {}",
        info.built_at
    );

    // source_modified_at: RFC3339 derived from the freshest source mtime.
    chrono::DateTime::parse_from_rfc3339(&info.source_modified_at)
        .unwrap_or_else(|error| panic!("source_modified_at must be RFC3339: {error}"));
    assert!(!info.stale);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_off_policy_never_caches() {
    let vault = policy_vault("cache-off", "off");
    fs::write(vault.root.join("docs").join("a.md"), "# A\n").unwrap();

    let first = build_vault_graph_cached(&vault).unwrap();
    let second = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(
        graph_builds(&vault.root),
        2,
        "off policy rebuilds every call"
    );
    assert_eq!(*second, *first);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_notify_policy_serves_stale_then_refreshes() {
    let vault = policy_vault("cache-notify", "notify");
    fs::write(vault.root.join("docs").join("a.md"), "# A\n").unwrap();

    let fresh = build_vault_graph_cached(&vault).unwrap();
    assert!(!fresh.staleness.stale);

    // Mutate: notify serves the CACHED graph and reports staleness.
    fs::write(vault.root.join("docs").join("a.md"), "# A\n[[b]]\n").unwrap();
    fs::write(vault.root.join("docs").join("b.md"), "# B\n").unwrap();
    let stale = build_vault_graph_cached(&vault).unwrap();
    assert!(stale.staleness.stale, "notify must report the staleness");
    assert_eq!(
        stale.staleness.built_at, fresh.staleness.built_at,
        "the served graph is the cached one (built_at unchanged)"
    );
    assert!(
        stale
            .graph
            .nodes()
            .iter()
            .all(|node| node.path != "docs/b.md"),
        "the stale graph must not contain the new node"
    );

    // Explicit refresh (the doctor --fix analog) rebuilds + re-caches.
    let refreshed = refresh_vault_graph(&vault).unwrap();
    assert!(!refreshed.staleness.stale);
    assert!(
        refreshed
            .graph
            .nodes()
            .iter()
            .any(|node| node.path == "docs/b.md")
    );

    // A follow-up cached call serves the refreshed graph.
    let again = build_vault_graph_cached(&vault).unwrap();
    assert!(!again.staleness.stale);
    assert!(
        again
            .graph
            .nodes()
            .iter()
            .any(|node| node.path == "docs/b.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_notify_version_identifies_served_artifact() {
    // StalenessInfo.version contracts to 'the fingerprint THIS ARTIFACT
    // WAS BUILT FROM'. Under stale_policy:notify, a mutated
    // vault serves the CACHED (V1) graph with stale=true — version must
    // identify that served V1 artifact, NOT the current V2 state. Stamping
    // state.version here would break the served-artifact coherence (the
    // overview would then report V2 while every derived number is V1).
    let vault = policy_vault("cache-notify-version", "notify");
    fs::write(vault.root.join("docs").join("a.md"), "# A\n").unwrap();
    let fresh = build_vault_graph_cached(&vault).unwrap();
    assert!(!fresh.staleness.stale);
    let v1 = fresh.staleness.version;

    // Mutate: notify serves the cached graph and reports staleness.
    fs::write(vault.root.join("docs").join("a.md"), "# A\n[[b]]\n").unwrap();
    fs::write(vault.root.join("docs").join("b.md"), "# B\n").unwrap();
    let stale = build_vault_graph_cached(&vault).unwrap();
    assert!(stale.staleness.stale, "notify must report the drift");
    assert_eq!(
        stale.staleness.version, v1,
        "version must identify the SERVED artifact (V1), not the current state (V2)"
    );
    assert!(
        stale
            .graph
            .nodes()
            .iter()
            .all(|node| node.path != "docs/b.md"),
        "the stale graph is the V1 artifact (no b.md)"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cached_graph_concurrent_readers_and_writers_stay_consistent() {
    let vault = scratch_vault("cache-concurrent");
    let docs = vault.root.join("docs");
    fs::write(docs.join("a.md"), "# A\n").unwrap();
    let _ = build_vault_graph_cached(&vault).unwrap();

    let root = vault.root.clone();
    let writers: Vec<_> = (0..2)
        .map(|w| {
            let root = root.clone();
            std::thread::spawn(move || {
                for round in 0..40 {
                    let path = root.join("docs").join(format!("w{w}.md"));
                    match round % 4 {
                        0 => fs::write(&path, format!("# W{w} r{round}\n[[a]]\n")).unwrap(),
                        1 => fs::write(&path, format!("# W{w} r{round} edited\n")).unwrap(),
                        2 => {
                            let renamed = root.join("docs").join(format!("w{w}-moved.md"));
                            if path.exists() {
                                fs::rename(&path, renamed).unwrap();
                            }
                        }
                        _ => {
                            let _ = fs::remove_file(root.join("docs").join(format!("w{w}.md")));
                            let _ =
                                fs::remove_file(root.join("docs").join(format!("w{w}-moved.md")));
                        }
                    }
                }
            })
        })
        .collect();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let root = root.clone();
            std::thread::spawn(move || {
                for _ in 0..60 {
                    let vault = nask_core::vault::Vault {
                        root: root.clone(),
                        prefix: "TEST".to_string(),
                        paths: nask_core::vault::PathsConfig::default(),
                    };
                    let cached = build_vault_graph_cached(&vault)
                        .unwrap_or_else(|error| panic!("concurrent read must not fail: {error}"));
                    // Every observed graph is self-consistent: it always
                    // contains the stable node a.md.
                    assert!(
                        cached.nodes().iter().any(|node| node.path == "docs/a.md"),
                        "the stable node must exist in every snapshot"
                    );
                }
            })
        })
        .collect();
    for handle in writers {
        handle.join().unwrap();
    }
    for handle in readers {
        handle.join().unwrap();
    }

    // After the writers settle, the final read reflects the final state
    // (w0/w1 files are deleted on round 3 mod 4 — only a.md remains).
    let final_graph = build_vault_graph_cached(&vault).unwrap();
    let names: Vec<_> = final_graph.nodes().iter().map(|n| n.path.clone()).collect();
    assert_eq!(
        names,
        vec!["docs/a.md".to_string()],
        "final state: {names:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn graph_stale_policy_parses_from_config() {
    let dir = temp_dir("policy-parse");
    let vault = Vault::init(&dir, "TEST").unwrap();
    assert_eq!(
        vault.graph_stale_policy().unwrap(),
        StalePolicy::Rebuild,
        "default"
    );

    for (text, expected) in [
        ("graph:\n  stale_policy: rebuild\n", StalePolicy::Rebuild),
        ("graph:\n  stale_policy: notify\n", StalePolicy::Notify),
        ("graph:\n  stale_policy: off\n", StalePolicy::Off),
    ] {
        fs::write(
            dir.join(".nask").join("nask.yaml"),
            format!("version: 1\nprefix: TEST\n{text}"),
        )
        .unwrap();
        assert_eq!(vault.graph_stale_policy().unwrap(), expected);
    }

    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: 1\nprefix: TEST\ngraph:\n  stale_policy: sometimes\n",
    )
    .unwrap();
    let error = vault.graph_stale_policy().unwrap_err();
    assert!(error.to_string().contains("stale_policy"), "{error}");
    assert!(matches!(error, VaultError::Config(_)));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn graph_build_counts_observability_tracks_per_vault() {
    let vault = scratch_vault("build-counts");
    fs::write(vault.root.join("docs").join("a.md"), "# A\n").unwrap();
    let before = graph_builds(&vault.root);
    let _ = build_vault_graph_cached(&vault).unwrap();
    let _ = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(graph_builds(&vault.root) - before, 1);
    assert!(GRAPH_BUILD_COUNTS.lock().unwrap().contains_key(&vault.root));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Vault-wide link integrity
// ---------------------------------------------------------------------------

use nask_core::graph::link_integrity;

/// Per-call unique directory numbering: the three integrity tests run in
/// ONE process — libtest runs them on parallel threads, so a shared
/// `temp_dir("integrity")` root would let one test's fixture files leak
/// into another's vault.
static INTEGRITY_RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Fixture vault exercising every link class: resolved wikilinks (plain +
/// aliased), an internal markdown link, an external markdown url (never
/// classified), a self-link per form, an unresolved target per form, a
/// trash-id ref, and a closed-archived-id ref. Issues are created first so
/// the docs can reference the discovered ids. Returns the vault plus the
/// trash and archived issue ids the fixture doc references.
fn integrity_vault() -> (Vault, String, String) {
    let run = INTEGRITY_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let vault = Vault::init(&temp_dir(&format!("integrity-{run}")), "TEST").expect("init");
    // Trash fixture: create the issue, then delete it (file removed, record
    // lands in trash.jsonl — refs to its id stay dangling).
    let deleted = issue::create_issue(&vault, "Trash victim", None).expect("issue");
    issue::delete_issue(&vault, &deleted.id).expect("delete issue");
    // Closed-archived fixture: closed the canonical way (the read → close
    // → write_issue flow compacts the record into closed.jsonl and removes
    // the markdown file — the hydrated archived node). Its body carries a
    // broken link that must NOT surface in any report (append-only history).
    let archived = create_and_close(&vault, "Archived ref", "[[gone-archive]] and [[b]]\n");
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");

    fs::write(
        vault.root.join("docs").join("b.md"),
        "---\nid: TEST-doc0002\ntitle: Beta\n---\n\n# Beta\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("docs").join("a.md"),
        format!(
            "---\nid: TEST-doc0001\ntitle: Alpha\n---\n\n# Alpha\n\n\
[beta](./b.md) and [root](docs/b.md) and [gone](docs/missing.md) and [ext](https://example.io)\n\
to [[b]] and [[b|Beta]] here.\n\
self [[a]] and id-self [[TEST-doc0001]].\n\
dangling [[no-such-doc]] trash [[{}]] archived [[{}]].\n",
            deleted.id, archived.id,
        ),
    )
    .unwrap();
    (vault, deleted.id, archived.id)
}

fn entry_for<'a>(
    report: &'a nask_core::graph::LinkIntegrityReport,
    target: &str,
    kind: &str,
) -> &'a nask_core::graph::LinkIntegrityEntry {
    report
        .entries
        .iter()
        .find(|entry| entry.target == target && entry.kind == kind)
        .unwrap_or_else(|| panic!("no {kind} entry for target {target}: {report:?}"))
}

#[test]
fn link_integrity_classifies_every_link_form_deterministically() {
    let (vault, trash_id, archived_id) = integrity_vault();
    let report = link_integrity(&vault, None).expect("integrity report");

    // Every link class: wikilinks resolve with the exact-then-stem
    // semantics; markdown links resolve strictly source-relative.
    let beta_md = entry_for(&report, "./b.md", "markdown_link");
    assert_eq!(
        beta_md.status,
        nask_core::graph::LinkIntegrityStatus::Resolved
    );
    assert_eq!(beta_md.resolved_to.as_deref(), Some("docs/b.md"));
    // The vault-root form does not resolve relative to its source file.
    let root_md = entry_for(&report, "docs/b.md", "markdown_link");
    assert_eq!(
        root_md.status,
        nask_core::graph::LinkIntegrityStatus::Unresolved,
        "the vault-root form is not a source-relative resolution: {root_md:?}"
    );
    let beta_wiki = entry_for(&report, "b", "wikilink");
    assert_eq!(
        beta_wiki.status,
        nask_core::graph::LinkIntegrityStatus::Resolved
    );
    assert_eq!(beta_wiki.resolved_to.as_deref(), Some("docs/b.md"));

    // The unresolved markdown link and the dangling wikilink.
    let gone = entry_for(&report, "docs/missing.md", "markdown_link");
    assert_eq!(
        gone.status,
        nask_core::graph::LinkIntegrityStatus::Unresolved
    );
    assert!(gone.resolved_to.is_none());
    let dangling = entry_for(&report, "no-such-doc", "wikilink");
    assert_eq!(
        dangling.status,
        nask_core::graph::LinkIntegrityStatus::Unresolved
    );

    // Self-links: by stem and by frontmatter id.
    for self_target in ["a", "TEST-doc0001"] {
        let entry = entry_for(&report, self_target, "wikilink");
        assert_eq!(entry.source, "docs/a.md");
        assert_eq!(
            entry.status,
            nask_core::graph::LinkIntegrityStatus::SelfLink
        );
        assert_eq!(entry.resolved_to.as_deref(), Some("docs/a.md"));
    }

    // The trash ref stays dangling but classifies as its own status.
    let trash = entry_for(&report, &trash_id, "wikilink");
    assert_eq!(trash.status, nask_core::graph::LinkIntegrityStatus::Trash);
    assert!(trash.resolved_to.is_none());

    // Archived ids resolve through the hydrated closed.jsonl record.
    let archived_entry = entry_for(&report, &archived_id, "wikilink");
    assert_eq!(
        archived_entry.status,
        nask_core::graph::LinkIntegrityStatus::Archived
    );
    assert!(
        archived_entry
            .resolved_to
            .as_deref()
            .is_some_and(|path| path.starts_with("issues/.archive/closed.jsonl#"))
    );

    // External URLs are never classified.
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.target != "https://example.io")
    );

    // Deterministic summary counts (3 resolved, 2 self, 3 unresolved, 1
    // trash, 1 archived) and stable (source, line, column) order — the
    // vault-root markdown form counts as unresolved.
    let summary = report.summary;
    assert_eq!(summary.total, 10);
    assert_eq!(summary.resolved, 3);
    assert_eq!(summary.self_links, 2);
    assert_eq!(summary.unresolved, 3);
    assert_eq!(summary.trash, 1);
    assert_eq!(summary.archived, 1);
    let lines: Vec<(String, usize, usize)> = report
        .entries
        .iter()
        .map(|entry| (entry.source.clone(), entry.line, entry.column))
        .collect();
    let mut sorted_lines = lines.clone();
    sorted_lines.sort();
    assert_eq!(
        lines, sorted_lines,
        "entries must be line-ordered per source"
    );

    // Archived-body links never appear: no entry cites the closed.jsonl
    // pseudo-path as its source, and the archived body's broken target
    // (`gone-archive`) is absent entirely.
    assert!(
        report
            .entries
            .iter()
            .all(|entry| !entry.source.starts_with("issues/.archive/"))
    );
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.target != "gone-archive")
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn link_integrity_ignores_fragment_only_links() {
    // In-document anchors (`#section`) are not vault references: they are
    // filtered from the integrity report like external URLs, so the
    // unresolved count reflects genuinely dangling vault links only
    // (anchor validity is MD051's job).
    let vault = Vault::init(&temp_dir("integrity-fragments"), "TEST").expect("init");
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");
    fs::write(
        vault.docs_dir().join("a.md"),
        "---\nid: TEST-doc0001\ntitle: Alpha\n---\n\n# Alpha\n\n[here](#alpha) and [gone](docs/missing.md)\n",
    )
    .unwrap();
    let report = link_integrity(&vault, None).expect("integrity report");
    assert!(
        report.entries.iter().all(|entry| entry.target != "#alpha"),
        "fragment-only links must not be classified: {report:?}"
    );
    assert_eq!(report.summary.total, 1);
    assert_eq!(report.summary.unresolved, 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn link_integrity_report_truncates_and_keeps_true_counts() {
    let (vault, _trash_id, _archived_id) = integrity_vault();
    let mut text = String::from("---\nid: TEST-doc0001\ntitle: Bulk\n---\n\n# Bulk\n\n");
    for index in 0..(nask_core::graph::LINK_REPORT_MAX_ENTRIES + 50) {
        let _ = writeln!(text, "miss-[[missing-{index:04}]]");
    }
    let _ = text.pop();
    fs::write(vault.root.join("docs").join("a.md"), text).unwrap();
    let report = link_integrity(&vault, None).expect("integrity report");
    assert_eq!(
        report.summary.total,
        nask_core::graph::LINK_REPORT_MAX_ENTRIES + 50
    );
    assert_eq!(report.summary.unresolved, report.summary.total);
    assert_eq!(report.summary.resolved, 0);
    assert!(report.truncated);
    assert_eq!(
        report.entries.len(),
        nask_core::graph::LINK_REPORT_MAX_ENTRIES
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn link_integrity_scope_filters_to_one_source() {
    let (vault, _trash_id, _archived_id) = integrity_vault();
    let report = link_integrity(&vault, Some("docs/a.md")).expect("scoped");
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.source == "docs/a.md")
    );
    assert_eq!(report.summary.total, 10);
    // An unknown scope yields an empty, untruncated report.
    let empty = link_integrity(&vault, Some("docs/nope.md")).expect("empty scope");
    assert_eq!(
        empty.entries,
        [] as [nask_core::graph::LinkIntegrityEntry; 0]
    );
    assert_eq!(empty.summary.total, 0);
    assert!(!empty.truncated);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Typed N-hop traversal: graph neighbors + graph path
// ---------------------------------------------------------------------------

use nask_core::graph::{TraversalDirection, TraversalEdge, TraversalOptions};

/// Fixture: a doc chain a → b → c (body-links), a cycle pair + self-link
/// (cycle.md links itself, iso, and back.md; back.md links cycle.md), an
/// isolated doc, and an issue supersedes edge (s1 supersedes s2 via
/// frontmatter).
static TRAVERSAL_RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn traversal_vault() -> (nask_core::vault::Vault, String, String) {
    let run = TRAVERSAL_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let vault = Vault::init(&temp_dir(&format!("traversal-{run}")), "TEST").expect("init");
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");
    fs::write(
        vault.root.join("docs").join("a.md"),
        "---\ntitle: A\n---\n\n# A\n\n[[b]]\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("docs").join("b.md"),
        "---\ntitle: B\n---\n\n# B\n\n[c](docs/c.md)\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("docs").join("c.md"),
        "---\ntitle: C\n---\n\n# C\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("docs").join("cycle.md"),
        "---\ntitle: Cycle\n---\n\n# Cycle\n\n[[cycle]] and [[iso]] and [[back]]\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("docs").join("back.md"),
        "---\ntitle: Back\n---\n\n# Back\n\n[[cycle]]\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("docs").join("iso.md"),
        "---\ntitle: Iso\n---\n\n# Iso\n\nnothing.\n",
    )
    .unwrap();
    let s1 = issue::create_issue(&vault, "Supersede one", None).expect("s1");
    let s2 = issue::create_issue(&vault, "Supersede two", None).expect("s2");
    let mut two = s2.clone();
    two.supersedes = vec![s1.id.clone()];
    // write s2's frontmatter edge under the per-issue lock discipline the
    // vault already enforces via write_issue
    issue::write_issue(&vault, &two).expect("s2 supersede edge");
    (vault, s1.id, s2.id)
}

const fn both() -> TraversalOptions {
    TraversalOptions {
        depth: 3,
        edge: TraversalEdge::All,
        direction: TraversalDirection::Both,
    }
}

#[test]
fn neighbors_enumerates_typed_multihop_results() {
    let (vault, _, _) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let options = TraversalOptions { depth: 2, ..both() };
    let result = graph.neighbors("docs/a.md", &options).expect("neighbors");
    assert!(result.node.id.is_none());
    assert_eq!(result.node.title.as_deref(), Some("A"));
    assert_eq!(result.node.kind, "doc");
    let b = result
        .neighbors
        .iter()
        .find(|hit| hit.node.path == "docs/b.md")
        .expect("b at depth 1");
    assert_eq!(b.depth, 1);
    assert_eq!(b.edge, "wikilink");
    let c = result
        .neighbors
        .iter()
        .find(|hit| hit.node.path == "docs/c.md")
        .expect("c at depth 2");
    assert_eq!(c.depth, 2);
    assert_eq!(c.edge, "wikilink");
    assert!(!result.truncated);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_self_links_never_hit_and_cycles_terminate() {
    let (vault, _, _) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let result = graph
        .neighbors("docs/cycle.md", &both())
        .expect("neighbors");
    assert!(
        !result
            .neighbors
            .iter()
            .any(|hit| hit.node.path == "docs/cycle.md"),
        "a self-link never produces a neighbor hit: {:?}",
        result.neighbors
    );
    // Cycle a<-b<-a edges terminate: back.md is found once.
    assert_eq!(
        result
            .neighbors
            .iter()
            .filter(|hit| hit.node.path == "docs/back.md")
            .count(),
        1
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_edges_and_direction_filter() {
    let (vault, _, _) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");

    // Out only from a: b (c is outside depth 1).
    let out = TraversalOptions {
        direction: TraversalDirection::Out,
        depth: 1,
        ..both()
    };
    let result = graph.neighbors("docs/a.md", &out).expect("out neighbors");
    let out_paths: Vec<&str> = result
        .neighbors
        .iter()
        .map(|hit| hit.node.path.as_str())
        .collect();
    assert_eq!(out_paths, vec!["docs/b.md"]);

    // In only from b: a.
    let in_ = TraversalOptions {
        direction: TraversalDirection::In,
        depth: 1,
        ..both()
    };
    let result = graph.neighbors("docs/b.md", &in_).expect("in neighbors");
    let in_paths: Vec<&str> = result
        .neighbors
        .iter()
        .map(|hit| hit.node.path.as_str())
        .collect();
    assert_eq!(in_paths, vec!["docs/a.md"]);

    // From cycle.md with direction out: iso + back only (never itself).
    let result = graph.neighbors("docs/cycle.md", &out).expect("out cycle");
    assert!(
        result
            .neighbors
            .iter()
            .all(|hit| hit.node.path != "docs/cycle.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_errors_are_loud_for_bounds_and_unknown_roots() {
    let (vault, _, _) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let error = graph
        .neighbors("docs/a.md", &TraversalOptions { depth: 0, ..both() })
        .expect_err("depth 0 is invalid");
    assert!(error.to_string().contains("depth"), "{error}");
    let error = graph
        .neighbors(
            "docs/a.md",
            &TraversalOptions {
                depth: nask_core::graph::TRAVERSAL_MAX_DEPTH + 1,
                ..both()
            },
        )
        .expect_err("depth beyond the cap is invalid");
    assert!(error.to_string().contains("depth"), "{error}");
    let error = graph
        .neighbors("docs/ghost.md", &both())
        .expect_err("an unknown root is invalid");
    assert!(error.to_string().contains("docs/ghost.md"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_bounded_and_deterministic() {
    let (vault, _, _) = traversal_vault();
    let mut text = String::from("# Hub\n\n");
    for index in 0..(nask_core::graph::TRAVERSAL_MAX_NEIGHBORS + 10) {
        let _ = writeln!(text, "hub-[[hub-{index:03}]]");
        fs::write(
            vault.root.join("docs").join(format!("hub-{index:03}.md")),
            "# leaf\n",
        )
        .unwrap();
    }
    text.pop();
    fs::write(vault.root.join("docs").join("hub.md"), text).unwrap();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let one = TraversalOptions { depth: 1, ..both() };
    let result = graph.neighbors("docs/hub.md", &one).expect("hub neighbors");
    assert!(result.truncated);
    assert_eq!(
        result.neighbors.len(),
        nask_core::graph::TRAVERSAL_MAX_NEIGHBORS
    );
    // Deterministic order: (depth, path).
    let paths: Vec<(usize, String)> = result
        .neighbors
        .iter()
        .map(|hit| (hit.depth, hit.node.path.clone()))
        .collect();
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(paths, sorted, "neighbors are (depth, path)-ordered");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_flags_truncation_at_exact_cap_with_deeper_reachable_nodes() {
    // A completed layer landing EXACTLY at the hit cap (128) while the
    // pending frontier still holds unvisited reachable nodes at a deeper hop
    // must report `truncated: true`: a loop-top `>=` break against a
    // post-layer `>` flag check would silently drop the 129th+ reachable
    // hits while reporting an apparently complete neighborhood.
    let (vault, _, _) = traversal_vault();
    let mut text = String::from("# Hub\n\n");
    for index in 0..nask_core::graph::TRAVERSAL_MAX_NEIGHBORS {
        let _ = writeln!(text, "hub-[[hub-{index:03}]]");
        fs::write(
            vault.root.join("docs").join(format!("hub-{index:03}.md")),
            "# leaf\n",
        )
        .unwrap();
    }
    // The first leaf reaches a deeper, still-unvisited node (`deeper.md`) at
    // the next hop: exactly 128 direct hits are served in depth-1, and the
    // 129th reachable hit exists behind the pending frontier.
    fs::write(
        vault.root.join("docs").join("hub-000.md"),
        "# leaf\n\n[[deeper]]\n",
    )
    .unwrap();
    fs::write(vault.root.join("docs").join("deeper.md"), "# deeper\n").unwrap();
    text.pop();
    fs::write(vault.root.join("docs").join("hub.md"), text).unwrap();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let two = TraversalOptions { depth: 2, ..both() };
    let result = graph.neighbors("docs/hub.md", &two).expect("hub neighbors");
    assert!(
        result.truncated,
        "exact-cap layer with a pending deeper reachable hit must flag truncation"
    );
    assert_eq!(
        result.neighbors.len(),
        nask_core::graph::TRAVERSAL_MAX_NEIGHBORS
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_serves_supersedes_edges_and_issue_targets() {
    let (vault, s1, s2) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    // An issue id resolves to its node path (the read surface resolves
    // references before the walk; ids resolve through the graph too).
    let s1_path = graph.resolve_target(&s1).expect("s1 node").to_string();
    let s2_path = graph.resolve_target(&s2).expect("s2 node").to_string();

    // From s2 --supersedes--> s1: s1 found at depth 1 with the supersedes edge.
    let result = graph.neighbors(&s2_path, &both()).expect("s2 neighbors");
    let s1_hit = result
        .neighbors
        .iter()
        .find(|hit| hit.node.id.as_deref() == Some(s1.as_str()))
        .expect("s1 via the supersedes edge");
    assert_eq!(s1_hit.edge, "supersedes");
    assert_eq!(s1_hit.depth, 1);
    assert_eq!(s1_hit.node.kind, "issue");

    // From s1 outward-only there is NO supersedes edge (asymmetry is the
    // data's shape); both directions reveal it through the reverse edge.
    let out_only = TraversalOptions {
        direction: TraversalDirection::Out,
        ..both()
    };
    let result = graph
        .neighbors(&s1_path, &out_only)
        .expect("s1 out neighbors");
    assert!(result.neighbors.is_empty(), "{result:?}");
    let result = graph
        .neighbors(&s1_path, &both())
        .expect("s1 both neighbors");
    assert!(
        result.neighbors.iter().any(|hit| hit.edge == "supersedes"),
        "{result:?}"
    );

    // The supersedes filter excludes body-link edges.
    let only_supersedes = TraversalOptions {
        edge: TraversalEdge::Supersedes,
        ..both()
    };
    let result = graph
        .neighbors("docs/cycle.md", &only_supersedes)
        .expect("cycle supersedes-only");
    assert!(result.neighbors.is_empty(), "{result:?}");

    // The wikilink filter excludes supersedes edges.
    let only_wikilink = TraversalOptions {
        edge: TraversalEdge::Wikilink,
        ..both()
    };
    let result = graph
        .neighbors(&s2_path, &only_wikilink)
        .expect("s2 wikilink-only");
    assert!(result.neighbors.is_empty(), "{result:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
fn neighbors_serves_dependency_edges_and_edge_filters() {
    let vault = Vault::init(&temp_dir("deps-traversal"), "TEST").expect("init");
    let blocked = issue::create_issue(&vault, "Blocked", None).expect("blocked");
    let blocker = issue::create_issue(&vault, "Blocker", None).expect("blocker");
    let mut edge = blocked.clone();
    edge.blocked_by = vec![blocker.id.clone()];
    issue::write_issue(&vault, &edge).expect("edge write");
    let mut mirror = blocker.clone();
    mirror.blocks = vec![blocked.id.clone()];
    issue::write_issue(&vault, &mirror).expect("mirror write");

    let graph = build_vault_graph_cached(&vault).expect("graph");
    let blocked_path = graph
        .resolve_target(&blocked.id)
        .expect("blocked node")
        .to_string();
    let blocker_path = graph
        .resolve_target(&blocker.id)
        .expect("blocker node")
        .to_string();

    // `blocked_by` out from the blocked issue: the blocker at depth 1.
    let options = TraversalOptions {
        depth: 1,
        edge: TraversalEdge::BlockedBy,
        direction: TraversalDirection::Out,
    };
    let result = graph.neighbors(&blocked_path, &options).expect("neighbors");
    assert_eq!(result.neighbors.len(), 1, "{result:?}");
    assert_eq!(
        result.neighbors[0].node.id.as_deref(),
        Some(blocker.id.as_str())
    );
    assert_eq!(result.neighbors[0].edge, "blocked_by");

    // `blocked_by` in from the blocker reveals the same edge reversed.
    let options = TraversalOptions {
        direction: TraversalDirection::In,
        ..options
    };
    let result = graph.neighbors(&blocker_path, &options).expect("neighbors");
    assert_eq!(result.neighbors.len(), 1, "{result:?}");
    assert_eq!(
        result.neighbors[0].node.id.as_deref(),
        Some(blocked.id.as_str())
    );

    // `blocks` walks the mirror field outward.
    let options = TraversalOptions {
        depth: 1,
        edge: TraversalEdge::Blocks,
        direction: TraversalDirection::Out,
    };
    let result = graph.neighbors(&blocker_path, &options).expect("neighbors");
    assert_eq!(result.neighbors.len(), 1, "{result:?}");
    assert_eq!(
        result.neighbors[0].node.id.as_deref(),
        Some(blocked.id.as_str())
    );
    assert_eq!(result.neighbors[0].edge, "blocks");

    // The dependency filters are disjoint from the other classes.
    let options = TraversalOptions {
        depth: 3,
        edge: TraversalEdge::Supersedes,
        direction: TraversalDirection::Both,
    };
    let result = graph.neighbors(&blocked_path, &options).expect("neighbors");
    assert!(result.neighbors.is_empty(), "{result:?}");

    // `all` carries the dependency edges.
    let result = graph.neighbors(&blocked_path, &both()).expect("neighbors");
    assert!(
        result.neighbors.iter().any(|hit| hit.edge == "blocked_by"),
        "{result:?}"
    );

    // The shortest-path walk honours the filter and reports the edge name.
    let path = graph
        .path(&blocked_path, &blocker_path, TraversalEdge::BlockedBy)
        .expect("path");
    assert!(path.found);
    assert_eq!(path.edges, vec!["blocked_by"]);
    let path = graph
        .path(&blocked_path, &blocker_path, TraversalEdge::Blocks)
        .expect("path");
    assert!(path.found);
    assert_eq!(path.edges, vec!["blocks"]);
    let path = graph
        .path(&blocked_path, &blocker_path, TraversalEdge::Supersedes)
        .expect("path");
    assert!(!path.found);

    // The wire names round-trip.
    assert_eq!(
        TraversalEdge::parse("blocked_by"),
        Some(TraversalEdge::BlockedBy)
    );
    assert_eq!(TraversalEdge::parse("blocks"), Some(TraversalEdge::Blocks));
    assert_eq!(TraversalEdge::BlockedBy.as_str(), "blocked_by");
    assert_eq!(TraversalEdge::Blocks.as_str(), "blocks");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn path_returns_the_deterministic_shortest_chain() {
    let (vault, _, _) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let found = graph
        .path("docs/a.md", "docs/c.md", TraversalEdge::All)
        .expect("path exists");
    assert!(found.found);
    assert_eq!(found.length, 2, "{found:?}");
    let node_paths: Vec<&str> = found.nodes.iter().map(|node| node.path.as_str()).collect();
    assert_eq!(node_paths, vec!["docs/a.md", "docs/b.md", "docs/c.md"]);
    assert_eq!(found.edges, vec!["wikilink", "wikilink"]);

    // A self-link never joins the chain: cycle -> iso is the direct edge.
    let found = graph
        .path("docs/cycle.md", "docs/iso.md", TraversalEdge::All)
        .expect("path via the cycle");
    assert!(found.found);
    assert_eq!(found.length, 1, "{found:?}");
    let chain: Vec<&str> = found.nodes.iter().map(|node| node.path.as_str()).collect();
    assert_eq!(chain, vec!["docs/cycle.md", "docs/iso.md"]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn path_no_path_is_a_loud_typed_result() {
    let (vault, _, _) = traversal_vault();
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let missing = graph
        .path("docs/iso.md", "docs/a.md", TraversalEdge::All)
        .expect("no-path is a result, not an error");
    assert!(!missing.found);
    assert_eq!(missing.nodes, [] as [nask_core::graph::TraversalNode; 0]);
    assert_eq!(missing.edges, [] as [&str; 0]);
    assert!(missing.note.is_some());
    assert!(
        missing
            .note
            .as_deref()
            .is_some_and(|note| note.contains("docs/a.md")),
        "the note names the unreachable endpoint: {missing:?}"
    );
    // Unknown endpoints error loudly.
    let error = graph
        .path("docs/ghost.md", "docs/a.md", TraversalEdge::All)
        .expect_err("unknown from-node errors");
    assert!(error.to_string().contains("docs/ghost.md"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn traversal_reuses_the_versioned_graph_cache() {
    let (vault, _, _) = traversal_vault();
    let vault_probe_root = vault.root.clone();
    let _ = build_vault_graph_cached(&vault).expect("warm the cache");
    let builds_before = graph_cache_builds(&vault_probe_root);
    let graph = build_vault_graph_cached(&vault).expect("graph");
    let _ = graph.neighbors("docs/a.md", &both()).expect("neighbors");
    let _ = graph
        .path("docs/a.md", "docs/c.md", TraversalEdge::All)
        .expect("path");
    // Traversal derives from the ALREADY-BUILT graph: no rebuild on reuse.
    assert_eq!(
        graph_cache_builds(&vault_probe_root) - builds_before,
        0,
        "neighbors/path must not trigger graph rebuilds"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Graph freshness across issue status moves (deferred -> open)
// ---------------------------------------------------------------------------

#[test]
fn doc_links_report_fresh_paths_after_issue_status_moves() {
    // Given an issue that moved deferred -> open, when the graph is
    // queried, the target path is the LIVE one — the fingerprint's
    // per-file path set changes with the move, so the next read
    // rebuilds (no stale issue paths).
    let run = TRAVERSAL_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let vault = Vault::init(&temp_dir(&format!("move-{run}")), "TEST").expect("init");
    let issue = issue::create_issue(&vault, "Deferred probe", None).expect("issue");
    issue::write_issue(&vault, &issue).expect("write issue");

    let doc = doc::create_doc(
        &vault,
        "doc",
        "Move Linker",
        Some(
            "## Related\n\n- Related issues: [[%ID%]]\n"
                .replace("%ID%", &issue.id)
                .as_str(),
        ),
    )
    .expect("doc");
    let _ = &doc;

    let before = build_vault_graph_cached(&vault).expect("graph before the move");
    let linker_path = "docs/knowledge/move-linker.md";
    assert_eq!(
        before.forward_links(linker_path),
        vec![format!("issues/open/{}-deferred-probe.md", issue.id)],
        "the issue lives at issues/open before the move"
    );

    // MOVE: open -> deferred (a file move between status directories).
    let mut moved = issue::read_issue(&vault, &issue.id).expect("read issue");
    moved.status = nask_core::issue::IssueStatus::Deferred;
    issue::write_issue(&vault, &moved).expect("status move");
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{}-deferred-probe.md", issue.id))
            .exists(),
        "the open copy is removed by the status move"
    );

    // The next graph read sees the NEW path — no stale entry survives.
    let after = build_vault_graph_cached(&vault).expect("graph after the move");
    assert_eq!(
        after.forward_links(linker_path),
        vec![format!("issues/deferred/{}-deferred-probe.md", issue.id)],
        "doc_links matches the live path after a status move"
    );
    assert!(
        after
            .nodes()
            .iter()
            .all(|node| node.path != format!("issues/open/{}.md", issue.id)),
        "the stale open path is not a node"
    );

    // Non-move metadata churn does not strand the graph: a label change
    // (content edit in place) keeps the path fresh with no false loss.
    let mut relabeled = issue::read_issue(&vault, &issue.id).expect("read issue");
    assert_no_staleness(&relabeled);
    relabeled.labels = vec!["relabeled".to_string()];
    issue::write_issue(&vault, &relabeled).expect("relabel in place");
    let still = build_vault_graph_cached(&vault).expect("graph after the label change");
    assert_eq!(
        still.forward_links(linker_path),
        vec![format!("issues/deferred/{}-deferred-probe.md", issue.id)],
        "the path survives in-place content changes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The doc-comment assertion seam (kept local so the fixture reads top
/// to bottom).
fn assert_no_staleness(issue: &nask_core::issue::Issue) {
    assert_eq!(issue.status, nask_core::issue::IssueStatus::Deferred);
}

// ---------------------------------------------------------------------------
// Post-rename verification report
// ---------------------------------------------------------------------------

/// The SHA-256 version token of a file's current bytes.
fn file_version(path: &std::path::Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    nask_core::edit_batch::version_for(&text)
}

#[test]
fn rename_report_identifies_every_touched_file_and_verifies() {
    // The report lists the renamed doc AND every inbound file whose links
    // were rewritten, and reports post-rename parse/lint/link verification
    // with zero broken links on a clean rename.
    let dir = temp_dir("rename-report");
    let vault = Vault::init(&dir, "NASK").unwrap();

    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path;

    let pre_version = file_version(&old_path);

    // One live doc inbound file linking `[[anchor]]` (the seam's current
    // supported inbound kind — issue/plain-markdown backlinkers are a
    // separate covered gap, see `rename_with_issue_backlinker_aborts_*`).
    doc::create_doc_with(
        &vault,
        "doc",
        "Other",
        Some("# Other\n\nSee [[anchor]]\n"),
        None::<&str>,
    )
    .unwrap();

    // Pre-rename inbound set (the files the rename will rewrite).
    let pre_graph = build_vault_graph(&vault).unwrap();
    let old_rel = "docs/anchor.md";
    let inbound = pre_graph.backlinks(old_rel);
    assert!(
        !inbound.is_empty(),
        "fixture must have inbound links: {inbound:?}"
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-new",
        &pre_version,
    )
    .expect("rename must succeed");

    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: &inbound,
            skipped: &[],
            managed_write: true,
            register: None,
            stale_forward_targets: &[],
        },
        &anchor.doc.to_markdown(),
    );
    assert!(report.changed, "the rename moved the file");
    assert!(report.reparse_ok, "re-parse of the renamed doc must pass");
    assert_eq!(
        report.new_lint_findings, 0,
        "a clean doc renames with no new lint findings"
    );
    assert_eq!(
        report.files_unresolved, 0,
        "no unresolved inbound files after rename"
    );
    assert!(report.all_resolved, "all inbound links resolve post-rename");
    assert!(
        report.touched.contains(&"docs/anchor-new.md".to_string()),
        "report must name the renamed doc: {:?}",
        report.touched
    );
    for path in &inbound {
        assert!(
            report.touched.contains(path),
            "report must name every rewritten inbound file {path}: {:?}",
            report.touched
        );
    }
    assert!(
        report.protected_touched,
        "an inbound nask doc is rewritten through the managed writer"
    );
    assert!(!report.history_appended, "rename appends no history entry");
    fs::remove_dir_all(&dir).ok();
}

/// The multiset delta the lint gate uses: findings present in `post` more
/// times than in `pre` (keyed by rule+message), proving
/// `report.new_lint_findings == delta(post, pre)` without reaching into
/// `nask_core::edit_batch` (its helper is `pub(crate)`).
fn delta_lint_findings(
    pre: &[nask_core::lint::Finding],
    post: &[nask_core::lint::Finding],
) -> usize {
    use std::collections::BTreeMap;
    let mut pre_counts = BTreeMap::new();
    for finding in pre {
        *pre_counts
            .entry((finding.rule.clone(), finding.message.clone()))
            .or_insert(0usize) += 1;
    }
    let mut post_counts = BTreeMap::new();
    let mut delta = 0usize;
    for finding in post {
        let key = (finding.rule.clone(), finding.message.clone());
        let count = post_counts.entry(key.clone()).or_insert(0usize);
        *count += 1;
        if *count > pre_counts.get(&key).copied().unwrap_or(0) {
            delta += 1;
        }
    }
    delta
}

#[test]
fn rename_report_reports_zero_new_lint_findings_on_a_predirty_doc() {
    // The rename lint figure is the TRUE delta the rename introduced
    // (post - pre, mirroring the unified seam), not the absolute count of
    // the resulting text. A pre-dirty doc (space-missing heading
    // `#No-space`, flagged by the markdownlint rules) renames to 0 NEW
    // findings: the rename moves the file and rewrites inbound links but
    // NEVER edits the body, so the pre-rename lint state equals the
    // post-rename state and the delta is zero. An absolute count would
    // count the doc's PRE-EXISTING finding as "new".
    let dir = temp_dir("rename-report-lint");
    let vault = Vault::init(&dir, "NASK").unwrap();

    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Dirty Anchor",
        Some("# Dirty Anchor\n\n#No-space heading\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path;
    let pre_version = file_version(&old_path);
    let pre_text = anchor.doc.to_markdown();
    let rules = nask_core::lint::MarkdownRules::default();
    let pre_lint = nask_core::lint::lint_markdown(&pre_text, &rules);
    assert!(
        !pre_lint.is_empty(),
        "the pre-rename doc must actually lint dirty: {} findings",
        pre_lint.len()
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "dirty-anchor-v2",
        &pre_version,
    )
    .expect("rename must succeed");

    let post_text = fs::read_to_string(&new_path).unwrap();
    let post_lint = nask_core::lint::lint_markdown(&post_text, &rules);
    let expected_delta = delta_lint_findings(&pre_lint, &post_lint);

    // delta == [post] - [pre]: the report's count is the diff, not the
    // absolute post-rename lint count.
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[]),
        &pre_text,
    );
    assert!(report.changed);
    assert!(report.reparse_ok, "the body still parses");
    assert_eq!(
        report.new_lint_findings,
        expected_delta,
        "the report must be the introduced delta (post - pre): report={}, pre={}, post={}",
        report.new_lint_findings,
        pre_lint.len(),
        post_lint.len()
    );
    assert_eq!(
        report.new_lint_findings,
        0,
        "the body is untouched by a rename, so a pre-dirty doc reports 0 NEW findings (delta), not its absolute count {}",
        post_lint.len()
    );
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn a_report_whose_destination_is_unreadable_degrades_and_never_claims_clean_links() {
    // The report's own enrichment is best effort. A destination that landed
    // but cannot be read degrades the report through
    // `verification_incomplete`: the move committed, so the report is still
    // returned — and it never reports the inbound files as verified.
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("rename-report-unreadable-destination");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Unreadable Anchor",
        Some("# Unreadable Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_text = anchor.doc.to_markdown();
    let new_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "unreadable-anchor-moved",
        &file_version(&anchor.path),
    )
    .expect("rename must land");

    let mut permissions = fs::metadata(&new_path).unwrap().permissions();
    permissions.set_mode(0o000);
    fs::set_permissions(&new_path, permissions).unwrap();

    let report = nask_core::graph::rename_report(
        &vault,
        &anchor.path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[]),
        &pre_text,
    );

    let mut permissions = fs::metadata(&new_path).unwrap().permissions();
    permissions.set_mode(0o644);
    fs::set_permissions(&new_path, permissions).unwrap();

    assert!(
        report.verification_incomplete.is_some(),
        "the unreadable destination is reported as incomplete verification: {report:?}"
    );
    assert!(
        !report.reparse_ok && report.new_lint_findings == 0 && !report.history_appended,
        "degraded enrichment fields carry their neutral values"
    );
    assert_eq!(report.files_resolved, 0, "nothing was verified");
    assert!(
        !report.all_resolved,
        "a degraded report never claims a clean move"
    );
    assert_eq!(
        report.all_resolved,
        report.files_unresolved == 0 && report.verification_incomplete.is_none(),
        "the invariant holds: all_resolved is exactly the verified-and-clean case"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Break the vault graph the way a real vault can: one unrelated Markdown
/// file whose bytes are not UTF-8. Written after the move, so the move's
/// own plan saw a sound graph and the report's fresh build cannot.
fn break_the_graph(vault: &nask_core::vault::Vault) {
    fs::write(vault.docs_dir().join("broken.md"), [0x23, 0x20, 0xff, 0xfe]).unwrap();
}

/// A report whose graph cannot be built states that it could not verify:
/// it never turns unverified files into confirmed staleness.
#[test]
fn a_degraded_report_names_no_unresolved_files() {
    let vault = scratch_vault("report-degraded-equals-unverified");
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Degraded Anchor",
        Some("# Degraded Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_text = anchor.doc.to_markdown();
    let linker = doc::create_doc_with(
        &vault,
        "doc",
        "Degraded Linker",
        Some("# Degraded Linker\n\n[[degraded-anchor]]\n"),
        None::<&str>,
    )
    .unwrap();
    let new_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "degraded-anchor-moved",
        &file_version(&anchor.path),
    )
    .expect("rename must land");
    let linker_rel = nask_core::graph::vault_relative_path(&vault, &linker.path);
    break_the_graph(&vault);

    let report = nask_core::graph::rename_report(
        &vault,
        &anchor.path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: std::slice::from_ref(&linker_rel),
            skipped: &[],
            managed_write: false,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );

    assert!(
        report.verification_incomplete.is_some(),
        "the graph failure is reported as incomplete verification: {report:?}"
    );
    assert_eq!(report.files_resolved, 0, "nothing was verified");
    assert_eq!(
        report.files_unresolved, 0,
        "unverified is not unresolved: {report:?}"
    );
    assert!(
        report.unresolved.is_empty(),
        "no file may be named without observation: {report:?}"
    );
    assert!(
        !report.all_resolved,
        "a degraded report never claims a clean move"
    );
    let notice = nask_core::graph::rename_verification_notice(&vault, &new_path, &report)
        .expect("a degraded report carries a notice");
    assert!(
        notice.contains("could not be completed"),
        "the notice names the reason: {notice}"
    );
    assert!(
        !notice.contains("still carry a reference"),
        "the notice makes no stale-file claim it did not verify: {notice}"
    );
    assert!(
        !notice.trim_end().ends_with(':'),
        "the notice carries no empty list: {notice}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A no-op move (`changed: false`) never claims a commit, however the
/// report degrades.
#[test]
fn a_noop_report_never_claims_a_commit() {
    let vault = scratch_vault("report-noop-degraded");
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Noop Anchor",
        Some("# Noop Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_text = anchor.doc.to_markdown();
    // The same stem: the transaction is a no-op and reports the unchanged
    // path.
    let same_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "noop-anchor",
        &file_version(&anchor.path),
    )
    .expect("a same-stem rename is a no-op");
    assert_eq!(same_path, anchor.path, "the path is unchanged");
    break_the_graph(&vault);

    let report = nask_core::graph::rename_report(
        &vault,
        &anchor.path,
        &same_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[]),
        &pre_text,
    );

    assert!(!report.changed, "the report records the no-op");
    assert!(
        report.verification_incomplete.is_some(),
        "the graph failure degrades the report: {report:?}"
    );
    let notice = nask_core::graph::rename_verification_notice(&vault, &same_path, &report)
        .expect("a degraded report carries a notice");
    assert!(
        !notice.contains("committed"),
        "a no-op move never claims a commit: {notice}"
    );
    assert!(
        notice.contains("made no change"),
        "the notice names the no-op: {notice}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_report_noop_when_path_unchanged() {
    // A same-stem rename is a no-op; the report reports changed: false and
    // names only the target doc.
    let dir = temp_dir("rename-report-noop");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Same",
        Some("# Same\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_version = file_version(&anchor.path);
    let new_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "same",
        &pre_version,
    )
    .expect("no-op rename must succeed");
    assert_eq!(new_path, anchor.path);

    let report = nask_core::graph::rename_report(
        &vault,
        &anchor.path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[]),
        &anchor.doc.to_markdown(),
    );
    assert!(!report.changed, "same-path rename is a no-op");
    assert!(!report.touched.is_empty(), "report names the target doc");
    assert!(report.all_resolved);
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn rename_report_derives_both_sides_in_the_graphs_spelling() {
    // The caller holds the document by its resolved write path while the move
    // reports the walked address. A report that takes the `from` side as given
    // compares two spellings of one document: the moved document stays in the
    // touched set under a path the vault no longer holds, and a protected
    // reference inside it is looked up at a file that does not exist. Both
    // sides are un-resolved before anything is compared or emitted.
    use std::os::unix::fs::symlink;

    let dir = temp_dir("rename-report-symlinked");
    let vault = Vault::init(&dir, "NASK").unwrap();
    doc::create_doc_with(
        &vault,
        "doc",
        "Alpha",
        Some("# Alpha\n\nbody\n\n## Related\n\n- [[alpha]]\n"),
        None::<&str>,
    )
    .unwrap();
    let storage = vault.root.join("storage");
    fs::rename(vault.docs_dir(), &storage).unwrap();
    symlink(&storage, vault.docs_dir()).unwrap();
    // The reader resolves the walk's spelling to the write path, which is what
    // a transport passes the report.
    let current = doc::read_doc(
        &vault,
        &vault
            .docs_dir()
            .join("knowledge/alpha.md")
            .display()
            .to_string(),
    )
    .unwrap();
    let outcome =
        doc::doc_rename_checked_reporting(&vault, "alpha", "alpha-two", &current.version())
            .expect("the rename lands under a symlinked docs root");
    assert!(
        outcome
            .rewritten
            .iter()
            .any(|path| path == "docs/knowledge/alpha.md"),
        "the fixture puts the moved document in its own rewritten set: {:?}",
        outcome.rewritten
    );

    let report = nask_core::graph::rename_report(
        &vault,
        &current.path,
        &outcome.path,
        nask_core::graph::RenameCoverage {
            rewritten: &outcome.rewritten,
            skipped: &outcome.skipped,
            managed_write: outcome.managed_write,
            register: Some(&outcome.register),
            stale_forward_targets: &outcome.stale_forward_targets,
        },
        &current.doc.to_markdown(),
    );
    assert_eq!(
        report.touched,
        vec!["docs/knowledge/alpha-two.md".to_string()],
        "the moved document is reported once, at its destination: {report:?}"
    );
    assert_eq!(
        report.files_resolved, 0,
        "a self-link is not an inbound file: {report:?}"
    );
    assert!(report.all_resolved, "{report:?}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn rename_report_counts_broken_inbound_links() {
    // An inbound file that does not resolve to the renamed doc is counted
    // broken and fails the report's `all_resolved`. The setup forces the miss:
    // a touched file that references a target the rename machinery did not
    // rebind points nowhere.
    let dir = temp_dir("rename-report-broken");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path;
    let pre_version = file_version(&old_path);
    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-new",
        &pre_version,
    )
    .expect("rename must succeed");

    // A "touched" file whose reference to the renamed doc does NOT
    // resolve (it names a target that does not exist).
    let phantom = vault.docs_dir().join("phantom.md");
    fs::write(&phantom, "# Phantom\n\nSee [[anchor-old-name]]\n").unwrap();

    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&["docs/phantom.md".to_string()]),
        &anchor.doc.to_markdown(),
    );
    assert_eq!(
        report.files_unresolved, 1,
        "the phantom inbound file must count as an unresolved file"
    );
    assert!(
        !report.all_resolved,
        "a broken inbound link fails the report"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn rename_report_flags_a_self_referencing_documents_body_revision() {
    // A document that names itself is in its own rewrite set, so its body
    // is written through the managed path. The report says so, and still
    // names the document at its new path rather than at the old one.
    let dir = temp_dir("rename-report-self");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Self Anchor",
        Some("# Self Anchor\n\n- [[self-anchor]]\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path.clone();
    let pre_text = anchor.doc.to_markdown();
    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "self-anchor-v2",
        &file_version(&old_path),
    )
    .expect("rename must succeed");

    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: &["docs/self-anchor.md".to_string()],
            skipped: &[],
            managed_write: true,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );
    assert!(
        report.history_appended,
        "the moved body was revised through the managed write path"
    );
    assert!(
        report.protected_touched,
        "the managed writer owns the moved document's auto fields and History"
    );
    assert!(
        report.all_resolved,
        "the self reference resolves after the move: {:?}",
        report.unresolved
    );
    assert_eq!(
        report.touched,
        vec!["docs/self-anchor-v2.md".to_string()],
        "the document is named at its new path only"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn rename_report_reports_no_history_entry_when_the_type_manages_none() {
    // A self-referencing document is in its own rewrite set, but the
    // managed write appends no history entry when the document's type
    // disables that section. The report states the observed effect, not
    // the membership of the rewrite set.
    let dir = temp_dir("rename-report-self-no-history");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}doc_sections:\n  runbook:\n    history: false\n"),
    )
    .unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "runbook",
        "Self Runbook",
        Some("# Self Runbook\n\n- [[self-runbook]]\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_text = anchor.doc.to_markdown();
    assert!(
        !pre_text.contains("## History"),
        "the fixture's type must manage no history section: {pre_text}"
    );
    let old_path = anchor.path;
    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "self-runbook-v2",
        &file_version(&old_path),
    )
    .expect("rename must succeed");
    let renamed = fs::read_to_string(&new_path).unwrap();
    assert!(
        renamed.contains("[[self-runbook-v2]]"),
        "the self reference is rewritten: {renamed}"
    );
    assert!(
        !renamed.contains("## History"),
        "the type manages no history section: {renamed}"
    );

    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: &["docs/self-runbook.md".to_string()],
            skipped: &[],
            managed_write: true,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );
    assert!(
        !report.history_appended,
        "a type that manages no history section gained no entry"
    );
    assert!(
        report.protected_touched,
        "the managed writer still owns the moved document's auto fields"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn rename_report_counts_inbound_files_not_references() {
    // The report's subject is the covered files. One linker carrying three
    // references to the moved document is one resolved file — the
    // file-labelled fields are the contract, and the count never pretends
    // to be an occurrence count.
    let dir = temp_dir("rename-report-file-count");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path.clone();
    let pre_text = anchor.doc.to_markdown();
    doc::create_doc_with(
        &vault,
        "doc",
        "Linker",
        Some("# Linker\n\n- [[anchor]]\n- [[anchor]]\n- [[anchor]]\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_graph = build_vault_graph(&vault).unwrap();
    let inbound = pre_graph.backlinks("docs/anchor.md");
    assert_eq!(
        inbound,
        vec!["docs/knowledge/linker.md".to_string()],
        "one file carries the three references"
    );
    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-new",
        &file_version(&old_path),
    )
    .expect("rename must succeed");
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: &inbound,
            skipped: &[],
            managed_write: true,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );
    assert_eq!(
        report.files_resolved, 1,
        "one linker is one resolved file, however many references it carries"
    );
    assert_eq!(report.files_unresolved, 0);
    assert!(report.all_resolved);
    assert!(
        report.protected_touched,
        "the inbound doc is rewritten through the managed writer"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn rename_report_counts_a_skipped_path_unresolved_and_never_touches_it() {
    // A protected reference is never rewritten, so the file it sits in is
    // unresolved — and it is not a touched file: the move changed none of
    // its bytes.
    let dir = temp_dir("rename-report-skipped");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    // The candidate is real: its only reference to the anchor sits inside
    // its managed `## Comments` span, so the rename may not rewrite it.
    let linker = managed_doc_with_comment(
        &vault,
        "Span Only Linker",
        "# Span Only Linker\n",
        "See [[anchor]] for details.",
    );
    let old_path = anchor.path.clone();
    let pre_text = anchor.doc.to_markdown();
    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-new",
        &file_version(&old_path),
    )
    .expect("rename must succeed");
    let skipped = vec![linker];
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: &[],
            skipped: &skipped,
            managed_write: false,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );
    assert_eq!(
        report.files_unresolved, 1,
        "the skipped file is counted among the unresolved ones"
    );
    assert_eq!(report.unresolved, skipped);
    assert!(!report.all_resolved);
    assert_eq!(
        report.touched,
        vec!["docs/anchor-new.md".to_string()],
        "a skipped file was not touched"
    );
    assert!(
        nask_core::graph::rename_verification_notice(&vault, &new_path, &report)
            .is_some_and(|notice| notice.contains("docs/knowledge/span-only-linker.md")),
        "the notice names the skipped file"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_post_commit_notice_states_that_the_rename_committed() {
    // An `all_resolved: false` after the pre-commit gate passed is a contract
    // violation: the rename has already committed, so the message must say
    // so, name the new path and the files that still point at the old one,
    // and never claim the rename failed or left a partial state.
    let dir = temp_dir("rename-report-notice");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path.clone();
    let pre_version = file_version(&old_path);
    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-new",
        &pre_version,
    )
    .expect("rename must succeed");

    let phantom = vault.docs_dir().join("phantom.md");
    fs::write(&phantom, "# Phantom\n\nSee [[anchor-old-name]]\n").unwrap();
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&["docs/phantom.md".to_string()]),
        &anchor.doc.to_markdown(),
    );
    assert!(!report.all_resolved, "the fixture must fail the link check");
    assert_eq!(
        report.unresolved,
        vec!["docs/phantom.md".to_string()],
        "the report names the file that still points at the old path"
    );

    let notice = nask_core::graph::rename_verification_notice(&vault, &new_path, &report)
        .expect("a report that fails the link check produces a notice");
    assert!(
        notice.contains("the rename committed"),
        "the notice states the rename committed: {notice}"
    );
    assert!(
        notice.contains("docs/anchor-new.md"),
        "the notice names the new path: {notice}"
    );
    assert!(
        !notice.contains(&vault.root.display().to_string()),
        "the notice names no absolute vault root: {notice}"
    );
    assert!(
        notice.contains("docs/phantom.md"),
        "the notice names the unresolved file: {notice}"
    );
    assert!(
        !notice.to_lowercase().contains("failed"),
        "the notice never claims the rename failed: {notice}"
    );
    assert!(
        rename_verification_notice_is_absent_when_clean(&vault, &old_path, &new_path, &anchor),
        "a clean report produces no notice"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A clean report — every planned inbound file resolving — produces no
/// notice: the notice exists for the contract violation alone.
fn rename_verification_notice_is_absent_when_clean(
    vault: &Vault,
    old_path: &Path,
    new_path: &Path,
    anchor: &nask_core::doc::Doc,
) -> bool {
    let report = nask_core::graph::rename_report(
        vault,
        old_path,
        new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[]),
        &anchor.doc.to_markdown(),
    );
    report.all_resolved
        && nask_core::graph::rename_verification_notice(vault, new_path, &report).is_none()
}

#[test]
fn rename_with_issue_backlinker_is_rewritten_and_reported() {
    // The rename seam's inbound rewrite is KIND-AWARE — a LIVE ISSUE
    // backlinker is resolved through the unified resolver and rewritten
    // through the issue writer (canonical render), instead of aborting the
    // rename loudly because `doc::read_doc` is docs-only. The renamed doc's
    // links and the issue's rewritten link both resolve; nothing partial is
    // lost.
    let dir = temp_dir("rename-issue-inbound");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path;
    let pre_version = file_version(&old_path);
    // The issue backlinker is a LIVE graph backlink.
    let issue = issue::create_issue(&vault, "Tracker", Some("See [[anchor]]")).unwrap();
    let pre_graph = build_vault_graph(&vault).unwrap();
    assert!(
        pre_graph
            .backlinks("docs/anchor.md")
            .iter()
            .any(|p| p.starts_with("issues/")),
        "the issue must be a graph backlink of the anchor"
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-v2",
        &pre_version,
    )
    .expect("a live issue backlinker must not abort the rename");
    assert!(new_path.is_file());
    assert!(
        !old_path.is_file(),
        "the doc must have MOVED to the new path"
    );

    // The issue's inbound wikilink was rewritten to the new stem.
    let issue_path =
        nask_core::issue::issue_path_for(&vault, None, issue.status, &issue.id, "tracker");
    let rewritten_issue = fs::read_to_string(&issue_path).expect("rewritten issue file");
    assert!(
        rewritten_issue.contains("[[anchor-v2]]"),
        "the issue inbound link must be rewritten: {rewritten_issue}"
    );
    assert!(
        !rewritten_issue.contains("[[anchor]]\n"),
        "no stale old-stem wikilink may remain: {rewritten_issue}"
    );
    // The rewritten issue re-parses as a valid live issue.
    let reparsed = issue::read_issue(&vault, &issue.id).expect("rewritten issue re-parses");
    assert_eq!(reparsed.id, issue.id);
    assert!(
        reparsed.body.contains("[[anchor-v2]]"),
        "the issue body carries the rewritten link"
    );

    // The report names the issue inbound file; its link resolves.
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[format!(
            "issues/{}/{}",
            issue.status, issue.id
        )]),
        &anchor.doc.to_markdown(),
    );
    assert_eq!(report.files_unresolved, 0, "rewritten issue link resolves");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn rename_with_plain_markdown_backlinker_is_rewritten_and_reported() {
    // A PLAIN Markdown backlinker under docs/ (a file that is not a nask
    // doc) is rewritten by the seam and appears in the report's touched set
    // with links resolving — the unauthored-file kind the graph already
    // treats as a node is renamed cleanly.
    let dir = temp_dir("rename-plain-inbound");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let anchor = doc::create_doc_with(
        &vault,
        "changelog",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let old_path = anchor.path;
    let pre_version = file_version(&old_path);
    // A plain markdown file under docs/ that is NOT a nask doc.
    let plain = vault.docs_dir().join("plain-note.md");
    fs::write(&plain, "# Plain\n\nSee [[anchor]]\n").unwrap();
    let pre_graph = build_vault_graph(&vault).unwrap();
    let plain_rel = "docs/plain-note.md";
    assert!(
        pre_graph
            .backlinks("docs/anchor.md")
            .contains(&plain_rel.to_string()),
        "the plain file must be a graph backlink"
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &old_path.display().to_string(),
        "anchor-v3",
        &pre_version,
    )
    .expect("a plain backlinker must rename cleanly");
    assert!(new_path.is_file());

    // The plain file's link was rewritten to the new stem and resolves.
    let rewritten = fs::read_to_string(&plain).unwrap();
    assert!(
        rewritten.contains("[[anchor-v3]]"),
        "plain inbound link must be rewritten: {rewritten}"
    );
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[plain_rel.to_string()]),
        &anchor.doc.to_markdown(),
    );
    assert!(
        report.touched.contains(&plain_rel.to_string()),
        "report must name the plain inbound file"
    );
    assert_eq!(report.files_unresolved, 0, "rewritten plain link resolves");
    assert!(report.all_resolved);
    assert!(
        !report.protected_touched,
        "a plain-Markdown rewrite changes link bytes alone, not managed content"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Deterministic vault overview
// ---------------------------------------------------------------------------

#[test]
fn vault_overview_counts_types_statuses_and_archives() {
    // The overview aggregates doc-type counts, issue-status distribution,
    // and the archived-issue count from the vault's live state.
    let dir = temp_dir("overview-counts");
    let vault = Vault::init(&dir, "TEST").unwrap();

    doc::create_doc_with(
        &vault,
        "doc",
        "Alpha",
        Some("# Alpha\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    doc::create_doc_with(
        &vault,
        "doc",
        "Beta",
        Some("# Beta\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    doc::create_doc_with(
        &vault,
        "adr",
        "Gamma",
        Some("# Gamma\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    // One plain (unimported) file under docs/.
    fs::write(vault.docs_dir().join("plain.md"), "# Plain\n\nnote\n").unwrap();

    // Two live issues: one open, one in_progress (moved by status write).
    issue::create_issue(&vault, "Open task", None).unwrap();
    let mut in_progress = issue::create_issue(&vault, "Doing task", None).unwrap();
    in_progress.status = issue::IssueStatus::InProgress;
    issue::write_issue(&vault, &in_progress).unwrap();

    // One closed-archived issue (hydrated into the graph via the
    // canonical close → write_issue compaction flow).
    let mut done = issue::create_issue(&vault, "Done task", None).unwrap();
    done.close("done", "2026-08-04T10:00:00Z", false)
        .expect("close");
    issue::write_issue(&vault, &done).unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert_eq!(overview.docs.total, 3, "three nask docs: {overview:?}");
    assert_eq!(overview.docs.unimported, 1, "the plain file is unimported");
    let type_counts: std::collections::HashMap<&str, usize> = overview
        .docs
        .by_type
        .iter()
        .map(|(name, count)| (name.as_str(), *count))
        .collect();
    assert_eq!(type_counts.get("doc"), Some(&2), "two docs: {overview:?}");
    assert_eq!(type_counts.get("adr"), Some(&1), "one adr: {overview:?}");

    assert_eq!(overview.issues.total, 2, "two live issues");
    let status_counts: std::collections::HashMap<&str, usize> = overview
        .issues
        .by_status
        .iter()
        .map(|(name, count)| (name.as_str(), *count))
        .collect();
    assert_eq!(status_counts.get("open"), Some(&1), "{overview:?}");
    assert_eq!(status_counts.get("in_progress"), Some(&1), "{overview:?}");
    assert_eq!(overview.archived, 1, "one archived issue");
    fs::remove_dir_all(&dir).ok();
}

/// The overview counts registered documents beside the docs tree, with a
/// stale register entry excluded from every count.
#[test]
fn vault_overview_counts_registered_docs_beside_the_docs_tree() {
    let dir = temp_dir("overview-registered");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc(&vault, "doc", "Alpha", None).unwrap();
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nAuthored body.\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n  GONE.md: raw\n"),
    )
    .unwrap();

    // The listing serves both documents...
    let listing = doc::list_docs(&vault, None).unwrap();
    assert!(
        listing.docs.iter().any(|doc| doc.path == readme),
        "the register entry is listed"
    );
    assert_eq!(listing.docs.len(), 2, "{:?}", listing.docs);

    // ...and the overview counts the conformant docs-tree document plus
    // the resolvable registered document, never the stale entry.
    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert_eq!(
        overview.docs.total, 2,
        "the docs-tree and registered documents both count: {overview:?}"
    );
    assert_eq!(
        overview.docs.by_type,
        vec![("doc".to_string(), 1), ("raw".to_string(), 1)],
        "the frontmatter and register-declared types both count: {overview:?}"
    );
    assert_eq!(
        overview.docs.by_source.frontmatter, 1,
        "one docs-tree document: {overview:?}"
    );
    assert_eq!(
        overview.docs.by_source.register, 1,
        "one resolvable register entry: {overview:?}"
    );
    assert_eq!(overview.docs.unimported, 0, "{overview:?}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_issue_counts_match_list_issues() {
    // The overview derives issue totals + by_status from the cached graph's
    // node paths (status == directory) instead of re-scanning + re-parsing
    // every issue via `list_issues`. This pins the derived counts
    // byte-identical to `list_issues` across MANY statuses (open,
    // in_progress, closed->archived, deferred, plus a custom FSM status) so
    // the co-location can never drift from the canonical listing.
    let dir = temp_dir("overview-issue-parity");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let create =
        |vault: &Vault, title: &str| nask_core::issue::create_issue(vault, title, None).unwrap();
    let open = create(&vault, "Open");
    issue::write_issue(&vault, &open).unwrap();
    let mut doing = create(&vault, "Doing");
    doing.status = IssueStatus::InProgress;
    issue::write_issue(&vault, &doing).unwrap();
    let mut deferred = create(&vault, "Later");
    deferred.status = IssueStatus::Deferred;
    issue::write_issue(&vault, &deferred).unwrap();
    let mut reviewing = create(&vault, "In Review");
    reviewing.status = IssueStatus::Review;
    issue::write_issue(&vault, &reviewing).unwrap();
    // Closed -> compacts to the archive (never a live issue, always
    // counted in `archived`, never in by_status).
    let mut done = create(&vault, "Done");
    done.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    issue::write_issue(&vault, &done).unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview");
    let listed = issue::list_issues(&vault).expect("list_issues");
    let mut listed_status: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for issue in &listed {
        *listed_status.entry(issue.status.to_string()).or_default() += 1;
    }
    let listed_by_status: Vec<(String, usize)> = listed_status.into_iter().collect();
    assert_eq!(
        overview.issues.total,
        listed.len(),
        "derived total must equal list_issues total"
    );
    assert_eq!(
        overview.issues.by_status, listed_by_status,
        "derived by_status must equal list_issues by_status byte-identically"
    );
    assert_eq!(overview.archived, 1, "the closed issue is archived only");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_issue_counts_match_list_issues_projects() {
    // With `projects:` configured, live issues sit at
    // `issues/<project>/<status>/<id>.md`. The overview must group by the
    // issue's STATUS (frontmatter truth, what `list_issues` reports) —
    // NOT the project token / directory shape. A path-derived status
    // groups this fixture as [("alpha", 2)]; list_issues says
    // [("in_progress",1),("open",1)].
    let dir = temp_dir("overview-parity-projects");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: 1\nprefix: TEST\nprojects:\n  - alpha\n",
    )
    .unwrap();
    let open = issue::create_issue_full(
        &vault,
        "Open in proj",
        None,
        "task",
        None,
        None,
        Some("alpha"),
    )
    .unwrap();
    issue::write_issue(&vault, &open).unwrap();
    let mut doing = issue::create_issue_full(
        &vault,
        "Doing in proj",
        None,
        "task",
        None,
        None,
        Some("alpha"),
    )
    .unwrap();
    doing.status = IssueStatus::InProgress;
    issue::write_issue(&vault, &doing).unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview");
    let listed = issue::list_issues(&vault).expect("list_issues");
    let mut listed_status: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for issue in &listed {
        *listed_status.entry(issue.status.to_string()).or_default() += 1;
    }
    let listed_by_status: Vec<(String, usize)> = listed_status.into_iter().collect();
    assert_eq!(
        overview.issues.total,
        listed.len(),
        "project-layout derived total must equal list_issues"
    );
    assert_eq!(
        overview.issues.by_status, listed_by_status,
        "project-layout by_status must equal list_issues by_status byte-identically \
         (statuses, not project tokens): got {:?}",
        overview.issues.by_status
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_matches_list_issues_on_dir_status_mismatch() {
    // A doctor-repairable drift — frontmatter `status` disagrees with the
    // containing status dir. list_issues and the overview report the
    // FRONTMATTER token; a dir-derived count reports the dir token. Seeded:
    // file sits in issues/open/ but its frontmatter says in_progress.
    let dir = temp_dir("overview-parity-drift");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let issue = issue::create_issue(&vault, "Drift me", None).unwrap();
    issue::write_issue(&vault, &issue).unwrap();
    let open_dir = vault.issues_dir().join("open");
    let path = std::fs::read_dir(&open_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "md"))
        .expect("the open issue file");
    let text = std::fs::read_to_string(&path).unwrap();
    let drifted = text.replacen("status: \"open\"", "status: \"in_progress\"", 1);
    assert!(drifted != text, "the fixture must actually drift");
    std::fs::write(&path, drifted).unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview");
    let mut want: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for issue in issue::list_issues(&vault).expect("list_issues") {
        *want.entry(issue.status.to_string()).or_default() += 1;
    }
    let want: Vec<(String, usize)> = want.into_iter().collect();
    assert_eq!(
        overview.issues.by_status, want,
        "overview must report the FRONTMATTER status (== list_issues), not the dir token"
    );
    assert_eq!(
        want,
        vec![("in_progress".to_string(), 1)],
        "sanity: the seeded drift is frontmatter=in_progress"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_empty_and_archived_only_counts() {
    // Degenerate characterization: the empty vault yields zero issue counts,
    // and an archived-only vault (everything closed -> compacted) yields
    // zero LIVE issues with archived counted separately — never bogus
    // tokens.
    let dir = temp_dir("overview-empty-counts");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let overview = nask_core::graph::vault_overview(&vault).expect("overview");
    assert_eq!(overview.issues.total, 0, "empty vault: no live issues");
    assert_eq!(overview.issues.by_status, Vec::<(String, usize)>::new());
    assert_eq!(overview.archived, 0, "empty vault: no archived issues");
    fs::remove_dir_all(&dir).ok();

    let dir = temp_dir("overview-archived-only");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let mut done = issue::create_issue(&vault, "Done", None).unwrap();
    done.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    issue::write_issue(&vault, &done).unwrap();
    let overview = nask_core::graph::vault_overview(&vault).expect("overview");
    assert_eq!(overview.issues.total, 0, "all closed -> archived only");
    assert_eq!(overview.issues.by_status, Vec::<(String, usize)>::new());
    assert_eq!(overview.archived, 1, "the closed issue is archived");
    fs::remove_dir_all(&dir).ok();
}

/// A degenerate stem-less node path (unreachable from real `scan_vault`
/// files, reachable through the public `build_graph` with a raw "") must
/// not abort the indexed dangling pass — other nodes' links still resolve,
/// so nothing is (incorrectly) reported dangling. A linear `resolve` would
/// abort the whole pass mid-scan on a stem-less node and report dangling;
/// the indexed resolver is sound and does not reproduce that.
#[test]
fn dangling_index_degenerate_stemless_paths_take_the_sound_resolution() {
    let graph = build_graph(&[
        (String::new(), String::new()),
        ("docs/keep.md".to_string(), "body\n".to_string()),
        (
            "docs/lnk.md".to_string(),
            "[[keep]] and [m](keep.md)\n".to_string(),
        ),
    ]);
    assert_eq!(
        graph.dangling(),
        Vec::<(String, String)>::new(),
        "the stem-less node must not poison resolution of other nodes' links"
    );
    assert_eq!(graph.dangling_links("docs/lnk.md"), Vec::<String>::new());
}

#[test]
fn vault_overview_identifies_orphans_and_dangling() {
    // Orphan and dangling totals plus bounded previews.
    let dir = temp_dir("overview-orphans");
    let vault = Vault::init(&dir, "TEST").unwrap();

    // A fully isolated node (no links in, no links out).
    doc::create_doc_with(
        &vault,
        "doc",
        "Loner",
        Some("# Loner\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    // A node with a dangling wikilink (outbound-only — NOT an orphan).
    doc::create_doc_with(
        &vault,
        "doc",
        "Dangler",
        Some("# Dangler\n\nsee [[no-such-target]]\n"),
        None::<&str>,
    )
    .unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert!(
        overview.orphans >= 1,
        "the loner is an orphan: {overview:?}"
    );
    assert!(
        overview
            .orphan_preview
            .iter()
            .any(|p| p.ends_with("loner.md")),
        "orphan preview names the loner: {:?}",
        overview.orphan_preview
    );
    assert!(
        overview.dangling >= 1,
        "the dangling target is counted: {overview:?}"
    );
    assert!(
        overview
            .dangling_preview
            .iter()
            .any(|(_, target)| target == "no-such-target"),
        "dangling preview names the broken target: {:?}",
        overview.dangling_preview
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_reports_link_integrity_summary() {
    // The link-integrity summary rides the overview.
    let dir = temp_dir("overview-integrity");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc_with(
        &vault,
        "doc",
        "Resolving",
        Some("# Resolving\n\nsee [[target]]\n"),
        None::<&str>,
    )
    .unwrap();
    doc::create_doc_with(
        &vault,
        "doc",
        "Target",
        Some("# Target\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert!(
        overview.link_integrity.total >= 1,
        "the resolved link is classified: {:?}",
        overview.link_integrity
    );
    assert!(
        overview.link_integrity.resolved >= 1,
        "the wikilink resolves: {:?}",
        overview.link_integrity
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_clusters_connected_components() {
    // Top clusters by member count, deterministic.
    let dir = temp_dir("overview-clusters");
    let vault = Vault::init(&dir, "TEST").unwrap();
    // A 3-node connected component.
    doc::create_doc_with(&vault, "doc", "A", Some("# A\n\nsee [[b]]\n"), None::<&str>).unwrap();
    doc::create_doc_with(&vault, "doc", "B", Some("# B\n\nsee [[c]]\n"), None::<&str>).unwrap();
    doc::create_doc_with(&vault, "doc", "C", Some("# C\n\nsee [[a]]\n"), None::<&str>).unwrap();
    // A 2-node component.
    doc::create_doc_with(&vault, "doc", "X", Some("# X\n\nsee [[y]]\n"), None::<&str>).unwrap();
    doc::create_doc_with(&vault, "doc", "Y", Some("# Y\n\nsee [[x]]\n"), None::<&str>).unwrap();

    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert!(
        !overview.clusters.is_empty(),
        "at least one cluster: {overview:?}"
    );
    let sizes: Vec<usize> = overview.clusters.iter().map(|c| c.size).collect();
    assert!(
        sizes.windows(2).all(|w| w[0] >= w[1]),
        "clusters sorted by size desc: {sizes:?}"
    );
    assert_eq!(sizes[0], 3, "the three-node component leads: {sizes:?}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_clusters_stay_exact_and_deterministic_at_scale() {
    // Perf-shape guard. Cluster OUTPUT is observably correct either way
    // (deterministic union of the same components), so the timing invariant
    // cannot fail on wrong output alone; the test pins the algorithm
    // invariants at a scale where the O(n^2) self-scan shape is exercised
    // on every build and guards the index binding: the outer
    // `position(|c| c.path == node.path)` self-probe is dropped and every
    // forward-link target resolves by binary search over the sorted-by-path
    // Vec; a wrong index binding would MERGE components whose members
    // interleave in path-sort order.
    let dir = temp_dir("overview-clusters-scale");
    let vault = Vault::init(&dir, "TEST").unwrap();

    // Two 3-node rings whose members interleave in path-sort order
    // (sorted stems: alp-01(A) alp-02(B) bra-01(B) bra-02(A) cha-01(A)
    // cha-02(B)) — an index-mapping regression merges them into one
    // 6-node cluster.
    for (stem, next) in [
        ("alp-01", "bra-02"),
        ("bra-02", "cha-01"),
        ("cha-01", "alp-01"),
        ("alp-02", "bra-01"),
        ("bra-01", "cha-02"),
        ("cha-02", "alp-02"),
    ] {
        doc::create_doc_with(
            &vault,
            "doc",
            stem,
            Some(&format!("# {stem}\n\nsee [[{next}]]\n")),
            None::<&str>,
        )
        .unwrap();
    }
    // Scale fixtures: a 30-node ring, a 20-node chain, and 20 isolated
    // nodes push the union-find scan cost so the O(n^2) shape is what
    // gets exercised on every build.
    for index in 0..30 {
        let next = format!("ring-{:02}", (index + 1) % 30);
        let stem = format!("ring-{index:02}");
        doc::create_doc_with(
            &vault,
            "doc",
            &stem,
            Some(&format!("# Ring\n\nsee [[{next}]]\n")),
            None::<&str>,
        )
        .unwrap();
    }
    for index in 0..20 {
        let next = if index + 1 < 20 {
            format!("chain-{:02}", index + 1)
        } else {
            "chain-00".to_string()
        };
        let stem = format!("chain-{index:02}");
        doc::create_doc_with(
            &vault,
            "doc",
            &stem,
            Some(&format!("# Chain\n\nsee [[{next}]]\n")),
            None::<&str>,
        )
        .unwrap();
    }
    for index in 0..20 {
        let stem = format!("solo-{index:02}");
        doc::create_doc_with(&vault, "doc", &stem, Some("# Solo\n\nbody\n"), None::<&str>).unwrap();
    }

    let overview = nask_core::graph::vault_overview(&vault).expect("overview builds");
    let sizes: Vec<usize> = overview.clusters.iter().map(|c| c.size).collect();
    assert_eq!(
        sizes[0], 30,
        "the 30-node ring leads the ranking: {sizes:?}"
    );
    assert_eq!(sizes[1], 20, "the 20-node chain is second: {sizes:?}");
    assert_eq!(sizes[2], 3, "first interleaved component: {sizes:?}");
    assert_eq!(sizes[3], 3, "second interleaved component: {sizes:?}");

    // The two interleaved components are DISTINCT clusters with exact
    // membership — the index binding is correct.
    let interleaved: Vec<Vec<String>> = overview
        .clusters
        .iter()
        .filter(|c| c.size == 3)
        .map(|c| {
            let mut members = c.members.clone();
            members.sort();
            members
        })
        .collect();
    assert_eq!(interleaved.len(), 2, "the interleaved rings stay separate");
    let expected_a = [
        "docs/knowledge/alp-01.md",
        "docs/knowledge/bra-02.md",
        "docs/knowledge/cha-01.md",
    ];
    let expected_b = [
        "docs/knowledge/alp-02.md",
        "docs/knowledge/bra-01.md",
        "docs/knowledge/cha-02.md",
    ];
    let strings = |members: &[&str]| members.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert!(
        interleaved.contains(&strings(&expected_a)),
        "ring A must be its own cluster: {interleaved:?}"
    );
    assert!(
        interleaved.contains(&strings(&expected_b)),
        "ring B must be its own cluster: {interleaved:?}"
    );

    // Determinism: a second build (fresh graph over the same vault state)
    // yields byte-identical clusters.
    let second = nask_core::graph::vault_overview(&vault).expect("overview builds");
    assert_eq!(
        overview.clusters, second.clusters,
        "cluster output is deterministic across builds"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The `graph_clusters` union loop must stay sub-quadratic. A microbench
/// of the naive shape (Σ `forward_links` over all nodes, chain of N docs,
/// release) measures ~4× per doubling — Θ(n²) — while the claimed
/// O(n + E·log n) contract predicts ~2.0–2.3×; the union loop resolves
/// exact stem targets through one [`NodeIndex`] built in O(n), so a chain
/// (exact-stem links, the common case) grows ~2× per doubling.
///
/// Timing is inherently machine-dependent, so the assertion is a
/// per-doubling RATIO bound: 3.5 sits between quadratic (~4) and linear
/// (~2) with margin on both sides. Load is equalised across the two phases
/// by measuring them as an INTERLEAVED pair per repetition (a load burst
/// hits both sizes alike) after an untimed warm-up, and the statistic is
/// the MEDIAN of the per-repetition ratios. The cluster
/// OUTPUT invariant (a chain is exactly one component of size n, for both
/// sizes) is asserted alongside, so the timing gate can never pass on a
/// wrong index binding.
#[test]
fn graph_clusters_scale_growth_is_subquadratic() {
    /// Interleaved small/large pairs; the median needs an odd count.
    const REPETITIONS: usize = 7;
    /// Quadratic growth measures ~4x per doubling; anything at or above
    /// this bound is the regression signature.
    const RATIO_BOUND: f64 = 3.5;

    let chains = |n: usize| -> Vec<(String, String)> {
        (0..n)
            .map(|i| {
                let stem = format!("chain-{i:05}");
                let next = if i + 1 < n {
                    format!("chain-{:05}", i + 1)
                } else {
                    stem.clone()
                };
                (
                    format!("docs/{stem}.md"),
                    format!("# {stem}\n\nsee [[{next}]]\n"),
                )
            })
            .collect()
    };
    let timed = |graph: &nask_core::graph::Graph| {
        let start = std::time::Instant::now();
        let sizes: Vec<usize> = nask_core::graph::graph_clusters(graph)
            .iter()
            .map(|cluster| cluster.size)
            .collect();
        (start.elapsed(), sizes)
    };

    let small_graph = nask_core::graph::build_graph(&chains(1000));
    let large_graph = nask_core::graph::build_graph(&chains(2000));
    // Warm-up: pay the first-call costs (allocator growth, page faults)
    // on both sizes outside the measured pairs, so neither phase carries
    // them and both start from the same warm state.
    let (_, small_sizes) = timed(&small_graph);
    let (_, large_sizes) = timed(&large_graph);

    // Deterministic invariant: a chain is one connected component.
    assert_eq!(small_sizes, vec![1000], "chain of 1000 is one cluster");
    assert_eq!(large_sizes, vec![2000], "chain of 2000 is one cluster");

    let mut ratios = Vec::with_capacity(REPETITIONS);
    for _ in 0..REPETITIONS {
        let (small_time, _) = timed(&small_graph);
        let (large_time, _) = timed(&large_graph);
        ratios.push(large_time.as_secs_f64() / small_time.as_secs_f64());
    }
    ratios.sort_by(f64::total_cmp);
    let ratio = ratios[REPETITIONS / 2];

    assert!(
        ratio < RATIO_BOUND,
        "graph_clusters grew {ratio:.2}x per doubling (n=1000 -> 2000, median \
         of {REPETITIONS} interleaved pairs {ratios:.2?}); sub-quadratic \
         expected (< {RATIO_BOUND}), quadratic measures ~4x"
    );
}

/// Perf pin, SCALE test: `Graph::orphans()` over a seeded 10k-node
/// synthetic graph (the O(N²·L) hot path) must stay bounded in debug. The
/// fixture is synthesized IN the test; the timer starts after the graph is
/// built (only the orphan pass is timed). The index makes the orphan pass
/// ~pure index lookups, so the generous absolute bound absorbs a loaded
/// CI runner while a real regression to re-resolution trips it. The
/// in-crate deterministic discriminator
/// (`orphans_use_precomputed_index_without_re_resolving_links`) is the
/// fast-failing regression guard; this test is the wall-clock budget pin
/// (calibrated with a bound ≥5x the measured value).
#[test]
fn orphans_index_scale_stays_within_perf_budget() {
    // 6000-node ring (each node links the next two — never orphan
    // candidates) + 4000 isolated nodes (the orphan set).
    let mut files: Vec<(String, String)> = Vec::with_capacity(10_000);
    for i in 0..6000 {
        let a = format!("ring-{i:05}");
        let b = format!("ring-{:05}", (i + 1) % 6000);
        let c = format!("ring-{:05}", (i + 2) % 6000);
        files.push((
            format!("docs/{a}.md"),
            format!("# {a}\n\nsee [[{b}]] and [[{c}]]\n"),
        ));
    }
    for i in 0..4000 {
        let stem = format!("iso-{i:05}");
        files.push((format!("docs/{stem}.md"), format!("# {stem}\n\nbody\n")));
    }
    let graph = nask_core::graph::build_graph(&files);

    let start = std::time::Instant::now();
    let orphans = graph.orphans();
    let elapsed = start.elapsed();
    assert_eq!(
        orphans.len(),
        4000,
        "exactly the isolated nodes are orphans (deterministic)"
    );
    assert!(
        elapsed.as_secs_f64() < 0.5,
        "10k-node orphans() exceeded 500ms debug (post-index ~1-3ms; a reverted \
         O(N^2*L) re-resolution pass is minutes at this scale): {elapsed:?}"
    );
}

/// Perf pin, SCALE test: `dangling()` over the same seeded 10k-node graph
/// must stay bounded in debug. The indexed resolver makes the pass O(N+E);
/// the per-link linear `resolve()` (the O(E·N) class) would trip the
/// generous bound. The in-crate deterministic discriminator
/// (`dangling_uses_index_without_re_resolving_links`) is the fast-failing
/// guard; this is the wall-clock budget pin.
#[test]
fn dangling_index_scale_stays_within_perf_budget() {
    let mut files: Vec<(String, String)> = Vec::with_capacity(10_000);
    for i in 0..6000 {
        let a = format!("ring-{i:05}");
        let b = format!("ring-{:05}", (i + 1) % 6000);
        let c = format!("ring-{:05}", (i + 2) % 6000);
        files.push((
            format!("docs/{a}.md"),
            format!("# {a}\n\nsee [[{b}]] and [[{c}]]\n"),
        ));
    }
    for i in 0..4000 {
        let stem = format!("iso-{i:05}");
        files.push((format!("docs/{stem}.md"), format!("# {stem}\n\nbody\n")));
    }
    let graph = nask_core::graph::build_graph(&files);

    let start = std::time::Instant::now();
    let dangling = graph.dangling();
    let elapsed = start.elapsed();
    assert_eq!(
        dangling.len(),
        0,
        "the ring + isolated fixture has no dangling links"
    );
    assert!(
        elapsed.as_secs_f64() < 0.5,
        "10k-node dangling() exceeded 500ms debug (post-index ~1-3ms; a reverted \
         O(E*N) linear-resolve pass is seconds at this scale): {elapsed:?}"
    );
}

#[test]
fn vault_overview_version_is_stable_per_vault_state() {
    // The same vault state yields the same overview version; a mutation
    // invalidates it.
    let dir = temp_dir("overview-version");
    let vault = Vault::init(&dir, "TEST").unwrap();
    doc::create_doc_with(&vault, "doc", "One", Some("# One\n\nbody\n"), None::<&str>).unwrap();

    let first = nask_core::graph::vault_overview(&vault).expect("overview");
    let second = nask_core::graph::vault_overview(&vault).expect("overview");
    assert_eq!(first.version, second.version, "stable per vault state");

    // A mutation changes the graph fingerprint -> the overview version.
    doc::create_doc_with(&vault, "doc", "Two", Some("# Two\n\nbody\n"), None::<&str>).unwrap();
    let third = nask_core::graph::vault_overview(&vault).expect("overview");
    assert_ne!(
        first.version, third.version,
        "a mutation invalidates the overview version"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The archived pseudo-path is config-derived — a custom `paths.issues`
/// layout displays archived records under the configured tree, matching
/// the index's construction.
#[test]
fn archived_node_path_follows_configured_issues_root() {
    let dir = temp_dir("scan-paths-archive");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::create_dir_all(dir.join("board")).unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let mut issue = issue::create_issue(&vault, "Archived", None).unwrap();
    issue.close("done", "2026-09-14T00:00:00Z", false).unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    let expected = format!("board/.archive/closed.jsonl#{}", issue.id);
    let graph = build_vault_graph(&vault).unwrap();
    let archived = graph
        .archived()
        .iter()
        .find(|node| node.id == issue.id)
        .expect("archived node");
    assert_eq!(
        archived.path, expected,
        "the archived display path follows the configured issues root"
    );
    assert!(
        dir.join("board/.archive/closed.jsonl").is_file(),
        "the archive lives under the configured tree"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The unified `neighbors` view resolves an archived id through the same
/// config-derived key, so traversal on the archived node works under a
/// custom `paths.issues` layout.
#[test]
fn neighbors_on_an_archived_id_follows_configured_issues_root() {
    let dir = temp_dir("scan-paths-archive-neighbors");
    fs::create_dir_all(dir.join(".nask")).unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::create_dir_all(dir.join("board")).unwrap();

    let vault = Vault::discover(&dir).unwrap();
    let mut issue = issue::create_issue(&vault, "Archived", None).unwrap();
    issue.close("done", "2026-09-14T00:00:00Z", false).unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    let result = nask_core::unified::read_view(
        &vault,
        &issue.id,
        nask_core::unified::ReadView::Neighbors,
        &nask_core::unified::ReadViewOptions::default(),
    )
    .expect("neighbors view resolves an archived id under a custom layout");
    match result {
        nask_core::unified::ReadViewResult::Neighbors(neighbors) => {
            assert_eq!(
                neighbors.node.path,
                format!("board/.archive/closed.jsonl#{}", issue.id)
            );
            assert_eq!(neighbors.node.kind, "archived");
        }
        other => panic!("expected the neighbors view, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Managed comments-span scoping: the link-graph half of the v2 span row.
// A comment body is raw markdown under `### comment-<id>` headings; its
// links are comment content, never graph edges. The span mask is scoped to
// span ownership: only a managed entity (a nask doc, a live or archived
// issue) owns a tool-written thread — a plain file's user `## Comments`
// section is ordinary content and its links stay in the graph.
// ---------------------------------------------------------------------------

const SPAN_AUTHOR: &str = "Alice <alice@example.com>";
const SPAN_AT: &str = "2026-10-12T20:13:32Z";

/// A tool-written managed doc: real `create_doc` frontmatter and body, then
/// a real v2 comments section carrying `comment_body` as a top-level
/// comment. Returns the doc's vault-relative path.
fn managed_doc_with_comment(vault: &Vault, title: &str, body: &str, comment_body: &str) -> String {
    let created = doc::create_doc(vault, "doc", title, Some(body)).unwrap();
    let section = comment_add("", comment_body, SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    let text = fs::read_to_string(&created.path).unwrap();
    fs::write(&created.path, format!("{text}\n{section}")).unwrap();
    vault_relative_path(vault, &created.path)
}

/// A closed-archive snapshot record carrying `body` verbatim.
fn archived_issue(id: &str, body: &str) -> issue::Issue {
    issue::Issue {
        id: id.to_string(),
        title: "Archived span probe".to_string(),
        r#type: "task".to_string(),
        parent: None,
        status: IssueStatus::Closed,
        priority: issue::Priority::PriorityUnassigned,
        labels: Vec::new(),
        created_at: "2026-10-01T00:00:00Z".to_string(),
        updated_at: "2026-10-12T00:00:00Z".to_string(),
        body: body.to_string(),
        history: Vec::new(),
        subtasks: Vec::new(),
        related_issues: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        comments: Vec::new(),
        project: None,
        slug: String::new(),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    }
}

#[test]
fn a_link_inside_the_managed_comments_span_is_not_extracted() {
    let dir = temp_dir("span-mask-out");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let alpha = managed_doc_with_comment(
        &vault,
        "Alpha Doc",
        "# Alpha Doc\n",
        "See [[beta-doc]] and [[ghost-doc]] for details.",
    );

    let graph = build_vault_graph(&vault).unwrap();
    let node = graph
        .nodes()
        .iter()
        .find(|node| node.path == alpha)
        .expect("alpha node present");
    assert!(
        node.links.is_empty(),
        "span links must not be extracted: {:?}",
        node.links
    );
    assert!(
        graph.forward_links(&alpha).is_empty(),
        "a comment-body link is not an out-edge: {:?}",
        graph.forward_links(&alpha)
    );
    assert!(
        graph.backlinks(&beta).is_empty(),
        "a comment-body link is not a backlink: {:?}",
        graph.backlinks(&beta)
    );
    assert!(
        graph.dangling_links(&alpha).is_empty(),
        "a comment-body link cannot dangle: {:?}",
        graph.dangling_links(&alpha)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_plain_files_user_comments_links_stay_in_the_graph() {
    let dir = temp_dir("span-mask-plain");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    // A plain file owns no managed span: its user `## Comments` section is
    // ordinary content.
    fs::write(
        dir.join("docs/notes.md"),
        "# Notes\n\n## Comments\n\nUser text with [[beta-doc]].\n",
    )
    .unwrap();
    // A non-conformant file (frontmatter without the doc marker fields) is
    // plain too — the mask must not be kind-blind.
    fs::write(
        dir.join("docs/partial.md"),
        "---\ntitle: Partial notes\n---\n\n# Partial\n\n## Comments\n\nMore user text with [[beta-doc]].\n",
    )
    .unwrap();

    let graph = build_vault_graph(&vault).unwrap();
    for plain in ["docs/notes.md", "docs/partial.md"] {
        assert_eq!(
            graph.forward_links(plain),
            vec![beta.clone()],
            "a plain file's user-Comments link is a real edge: {plain}"
        );
        assert!(
            graph.backlinks(&beta).contains(&plain.to_string()),
            "the user-Comments link backlinks the target: {plain}"
        );
        assert!(
            graph.dangling_links(plain).is_empty(),
            "the user-Comments link resolves: {plain}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn cached_alignment_matches_the_full_build_for_a_masked_file() {
    let vault = scratch_vault("span-mask-align");
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let alpha = managed_doc_with_comment(&vault, "Alpha Doc", "# Alpha Doc\n", "See [[beta-doc]].");
    build_vault_graph_cached(&vault).unwrap();

    // Mutate the span in place: the alignment re-parses the changed file
    // only, and the cell must agree with a full rebuild of the same bytes.
    let alpha_path = vault.root.join(&alpha);
    let text = fs::read_to_string(&alpha_path).unwrap();
    let mutated = text.replace("See [[beta-doc]].", "See [[beta-doc]] and [[ghost-doc]].");
    assert_ne!(text, mutated, "the fixture must carry the link to mutate");
    fs::write(&alpha_path, mutated).unwrap();
    let incremental = build_vault_graph_cached(&vault).unwrap();
    let fresh = build_vault_graph(&vault).unwrap();

    assert_eq!(
        incremental.nodes(),
        fresh.nodes(),
        "the incremental cell and the full build must agree byte-for-byte"
    );
    let node = incremental
        .nodes()
        .iter()
        .find(|node| node.path == alpha)
        .expect("alpha node present");
    assert!(node.links.is_empty(), "span links masked: {:?}", node.links);
    assert!(
        incremental.forward_links(&alpha).is_empty() && incremental.backlinks(&beta).is_empty(),
        "no edge from the span after an alignment"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_integrity_report_excludes_span_links() {
    let dir = temp_dir("span-mask-integrity");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let alpha = managed_doc_with_comment(
        &vault,
        "Alpha Doc",
        "# Alpha Doc\n\nSee [the beta](beta-doc.md).\n",
        "See [[beta-doc]] and [[ghost-doc]] for details.",
    );

    let report = link_integrity(&vault, Some(&alpha)).unwrap();
    assert_eq!(
        report.summary.total, 1,
        "only the document link is reported: {:?}",
        report.entries
    );
    assert_eq!(report.entries[0].target, "beta-doc.md");
    assert_eq!(report.entries[0].source, alpha);
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.target != "beta-doc" && entry.target != "ghost-doc"),
        "span links are not document links: {:?}",
        report.entries
    );
    assert_eq!(report.summary.resolved, 1);
    assert_eq!(report.summary.unresolved, 0);
    assert_eq!(
        report.entries[0].resolved_to.as_deref(),
        Some(beta.as_str())
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn archived_records_extract_no_links_from_the_comments_span() {
    let dir = temp_dir("span-mask-archived");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("issues/.archive")).unwrap();
    let issue = archived_issue(
        "TEST-arch01",
        "Body with [[beta-doc]].\n\n## Comments\n\n### comment-c1\n\n\
         Alice <alice@example.com>, 2026-10-12T20:13:32Z\n\n\
         See [[beta-doc]] and [[ghost-doc]] in the thread.\n",
    );
    let line = serde_json::to_string(&issue).unwrap();
    fs::write(
        dir.join("issues/.archive/closed.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();

    let graph = build_vault_graph(&vault).unwrap();
    let node = graph
        .archived()
        .iter()
        .find(|node| node.id == issue.id)
        .expect("archived node hydrated");
    let targets: Vec<&str> = node.links.iter().map(|link| link.target.as_str()).collect();
    assert_eq!(
        targets,
        vec!["beta-doc"],
        "only the description link extracts; the span links stay out"
    );
    assert_eq!(
        node.markdown_links,
        [] as [nask_core::graph::MarkdownLink; 0]
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn marker_bearing_files_the_resolver_calls_plain_stay_unmasked() {
    // The mask's ownership test mirrors the resolver's kind, not the
    // frontmatter's shape: a managed span exists only in a nask doc under
    // the docs root or a live issue under the issues root. A file the
    // resolver calls PlainMarkdown keeps its user `## Comments` links in
    // the graph, whatever markers its frontmatter carries.
    let dir = temp_dir("span-mask-keying-plain");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let section = |body: &str| {
        comment_add("", body, SPAN_AUTHOR, SPAN_AT, None)
            .unwrap()
            .text
    };

    // `type` only — no auto fields, not the doc shape.
    fs::write(
        dir.join("docs/type-only.md"),
        format!(
            "---\ntype: notes\n---\n\n# Type Only\n\n{}",
            section("See [[beta-doc]].")
        ),
    )
    .unwrap();
    // Doc markers without `title` — fails the field-presence check.
    fs::write(
        dir.join("docs/missing-title.md"),
        format!(
            "---\ntype: doc\nid: TEST-n0tit1\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Missing Title\n\n{}",
            section("See [[beta-doc]].")
        ),
    )
    .unwrap();
    // Doc markers under the issues root — not the docs tree.
    fs::create_dir_all(dir.join("issues")).unwrap();
    fs::write(
        dir.join("issues/doc-markers.md"),
        format!(
            "---\ntype: doc\nid: TEST-1ss00d\ntitle: Markers\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Markers\n\n{}",
            section("See [[beta-doc]].")
        ),
    )
    .unwrap();
    // A full issue shape under the docs root: `parse_issue` succeeds, but
    // the resolver's live-issue test is "under the issues root AND
    // parses".
    let issue_shaped = format!(
        "---\nid: TEST-1ss001\ntitle: Issue shaped\ntype: task\nstatus: open\ncreated_at: 2026-10-01T00:00:00Z\nupdated_at: 2026-10-01T00:00:00Z\n---\n\n# Issue shaped\n\nBody.\n\n## History\n\n- 2026-10-01T00:00:00Z created\n\n{}",
        section("See [[beta-doc]].")
    );
    assert!(
        issue::parse_issue("docs/issue-shaped.md", &issue_shaped).is_ok(),
        "the fixture must be issue-shaped"
    );
    fs::write(dir.join("docs/issue-shaped.md"), &issue_shaped).unwrap();

    let graph = build_vault_graph(&vault).unwrap();
    for plain in [
        "docs/type-only.md",
        "docs/missing-title.md",
        "issues/doc-markers.md",
        "docs/issue-shaped.md",
    ] {
        assert_eq!(
            graph.forward_links(plain),
            vec![beta.clone()],
            "a plain file's user-Comments link is a real edge: {plain}"
        );
        assert!(
            graph.backlinks(&beta).contains(&plain.to_string()),
            "the user-Comments link backlinks the target: {plain}"
        );
        assert!(
            graph.dangling_links(plain).is_empty(),
            "the user-Comments link resolves: {plain}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_titleless_raw_doc_masks_its_managed_span() {
    // The built-in `raw` caliber declares `title` optional, so a
    // title-less raw doc is a conformant managed doc — the resolver
    // serves it and the comments tool writes its thread. Its span must
    // mask exactly like any other doc's.
    let dir = temp_dir("span-mask-titleless-raw");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let section = comment_add("", "See [[beta-doc]].", SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    let raw_path = dir.join("docs/raw-notes.md");
    fs::write(
        &raw_path,
        format!(
            "---\ntype: raw\nid: TEST-r4w001\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Raw Notes\n\n{section}"
        ),
    )
    .unwrap();
    let schema = doc::load_schema(&vault).unwrap();
    assert!(
        doc::nask_doc_problem(&schema, &raw_path).unwrap().is_none(),
        "the fixture is a conformant title-less raw doc"
    );

    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        graph.forward_links("docs/raw-notes.md").is_empty(),
        "the title-less raw doc's span links stay out: {:?}",
        graph.forward_links("docs/raw-notes.md")
    );
    assert!(
        !graph
            .backlinks(&beta)
            .contains(&"docs/raw-notes.md".to_string()),
        "no backlink from the title-less raw doc: {:?}",
        graph.backlinks(&beta)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_titled_raw_doc_still_masks_its_managed_span() {
    // The marker-complete raw form (the import caliber backfills a
    // title): masked like every other managed doc's span.
    let dir = temp_dir("span-mask-titled-raw");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let section = comment_add("", "See [[beta-doc]].", SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    fs::write(
        dir.join("docs/titled-raw.md"),
        format!(
            "---\ntype: raw\nid: TEST-r4w002\ntitle: Titled Raw\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Titled Raw\n\n{section}"
        ),
    )
    .unwrap();

    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        graph.forward_links("docs/titled-raw.md").is_empty(),
        "the titled raw doc's span links stay out: {:?}",
        graph.forward_links("docs/titled-raw.md")
    );
    assert!(
        !graph
            .backlinks(&beta)
            .contains(&"docs/titled-raw.md".to_string()),
        "no backlink from the titled raw doc: {:?}",
        graph.backlinks(&beta)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_marker_complete_file_under_the_templates_tree_stays_unmasked() {
    // `templates` is a resolver storage tree: the resolver refuses the
    // path outright (its storage-path guard rejects the component) and the
    // content walk excludes the tree, so no tool-written thread can exist
    // under it. The mask seam answers for the path when a graph is built
    // from explicit pairs: the file's `## Comments` content is the user's,
    // and its links stay in the graph.
    let dir = temp_dir("span-mask-templates");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let section = comment_add("", "See [[beta-doc]].", SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    let tpl_path = dir.join("docs/templates/tpl.md");
    fs::create_dir_all(dir.join("docs/templates")).unwrap();
    let template = format!(
        "---\ntype: doc\nid: TEST-tpl001\ntitle: Template\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Template\n\n{section}"
    );
    fs::write(&tpl_path, &template).unwrap();
    assert!(
        target::resolve(&vault, "docs/templates/tpl.md").is_err(),
        "the resolver refuses a templates-tree path outright"
    );
    let schema = doc::load_schema(&vault).unwrap();
    assert!(
        doc::nask_doc_problem(&schema, &tpl_path).unwrap().is_none(),
        "the doc-side surfaces still classify the file as a conformant doc"
    );

    let beta_text = fs::read_to_string(vault.root.join(&beta)).unwrap();
    let graph = build_graph(&[
        (beta.clone(), beta_text),
        ("docs/templates/tpl.md".to_string(), template),
    ]);
    assert_eq!(
        graph.forward_links("docs/templates/tpl.md"),
        vec![beta.clone()],
        "the templates file's user-Comments link is a real edge"
    );
    assert!(
        graph
            .backlinks(&beta)
            .contains(&"docs/templates/tpl.md".to_string()),
        "the user-Comments link backlinks the target: {:?}",
        graph.backlinks(&beta)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_recorded_builtin_only_residual_leaves_a_title_optional_override_unmasked() {
    // RECORDED RESIDUAL (deliberate): the seam reads the compiled
    // built-in manifest, and the vault's `doc_types:` overrides are not
    // in the cache fingerprint (`.nask/nask.yaml`), so an override that
    // flips a built-in type's `title` kind classifies by the built-in
    // answer here: the resolver serves this vault's title-less doc and
    // the comments tool writes its thread, while the graph leaves its
    // span unmasked — the symmetric half of the approximation boundary.
    // A schema-aware seam (with the config in the version) changes this
    // deliberately.
    let dir = temp_dir("span-mask-title-optional-override");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: optional\n",
    )
    .unwrap();
    let section = comment_add("", "See [[beta-doc]].", SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    let doc_path = dir.join("docs/titleless.md");
    fs::write(
        &doc_path,
        format!(
            "---\nid: TEST-t1t001\ntype: doc\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Titleless\n\n{section}"
        ),
    )
    .unwrap();
    let schema = doc::load_schema(&vault).unwrap();
    assert!(
        doc::nask_doc_problem(&schema, &doc_path).unwrap().is_none(),
        "the override manifest serves the title-less doc (the residual's premise)"
    );

    let graph = build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.forward_links("docs/titleless.md"),
        vec![beta],
        "the recorded residual leaves the span unmasked: the built-in answer wins here"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_recorded_schema_free_residual_keeps_masking_a_marker_complete_unknown_type() {
    // RECORDED RESIDUAL (deliberate): the seam reads the compiled
    // built-in manifest only — it cannot reach the vault's `doc_types:`
    // overrides, and `.nask/nask.yaml` is not in the cache fingerprint —
    // so a file carrying the full doc marker set (type plus the auto
    // fields and a title) is masked even when its declared type is
    // unknown to the built-in schema and the resolver reports
    // PlainMarkdown. This test pins the recorded boundary; a future
    // schema-aware seam changes it deliberately.
    let dir = temp_dir("span-mask-residual");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let section = comment_add("", "See [[beta-doc]].", SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    fs::write(
        dir.join("docs/unknown-type.md"),
        format!(
            "---\ntype: meeting-notes\nid: TEST-m33t01\ntitle: Unknown Type\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Unknown Type\n\n{section}"
        ),
    )
    .unwrap();

    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        graph.forward_links("docs/unknown-type.md").is_empty(),
        "the recorded residual keeps the marker-complete file masked: {:?}",
        graph.forward_links("docs/unknown-type.md")
    );
    assert!(
        !graph
            .backlinks(&beta)
            .contains(&"docs/unknown-type.md".to_string()),
        "no backlink from the recorded residual: {:?}",
        graph.backlinks(&beta)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The register as the graph's third scan source (repo-wide managed docs)
// ---------------------------------------------------------------------------

/// Declare `key` as a `raw` register entry through the real config writer.
fn register_raw(vault: &Vault, key: &str) {
    nask_core::config_edit::set_managed_path(vault, key, "raw", &[]).expect("register entry");
}

/// Remove `key` from the register through the real config writer.
fn unregister_raw(vault: &Vault, key: &str) {
    nask_core::config_edit::remove_managed_path(vault, key, &[]).expect("register removal");
}

#[test]
fn a_registered_file_is_a_graph_node_with_its_key_title_and_declared_type() {
    let dir = temp_dir("register-node");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(dir.join("README.md"), "# Front door\n\nRepository prose.\n").unwrap();
    register_raw(&vault, "README.md");

    let graph = build_vault_graph(&vault).unwrap();
    let node = graph
        .nodes()
        .iter()
        .find(|node| node.path == "README.md")
        .expect("the registered file is a node");
    assert_eq!(node.path, "README.md", "the register key is the node path");
    assert_eq!(
        node.title.as_deref(),
        Some("Front door"),
        "the title is derived from the first body heading"
    );
    assert_eq!(node.id, None, "a registered file carries no frontmatter id");
    assert_eq!(
        node.doc_type.as_deref(),
        Some("raw"),
        "the node carries the entry's declared type"
    );

    // A stale frontmatter block contributes no identity: the entry owns the
    // type, and the node reports no id, status or traversal edge from it.
    fs::write(
        dir.join("stale.md"),
        "---\nid: NASK-stale01\ntype: adr\nstatus: accepted\n\
         related_issues: [NASK-other1]\n---\n\n# Stale\n",
    )
    .unwrap();
    register_raw(&vault, "stale.md");
    let graph = build_vault_graph(&vault).unwrap();
    let stale = graph
        .nodes()
        .iter()
        .find(|node| node.path == "stale.md")
        .expect("the registered node");
    assert_eq!(stale.doc_type.as_deref(), Some("raw"));
    assert_eq!(stale.id, None, "the entry is the identity");
    assert_eq!(stale.status, None, "the entry carries no status");
    assert!(
        stale.related_issues.is_empty(),
        "the stale block contributes no traversal edge: {:?}",
        stale.related_issues
    );

    // A docs-tree doc keeps its frontmatter type, and an issue node names
    // no doc type — its frontmatter type is the issue type.
    fs::write(
        dir.join("docs/a.md"),
        "---\ntype: adr\ntitle: A\nid: TEST-a00001\n---\n\n# A\n",
    )
    .unwrap();
    let graph = build_vault_graph(&vault).unwrap();
    let doc_node = graph
        .nodes()
        .iter()
        .find(|node| node.path == "docs/a.md")
        .unwrap();
    assert_eq!(doc_node.doc_type.as_deref(), Some("adr"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_markdown_link_to_a_registered_file_resolves_and_backlinks() {
    let dir = temp_dir("register-md-link");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(dir.join("README.md"), "# Front door\n\nRepository prose.\n").unwrap();
    fs::write(
        dir.join("docs/a.md"),
        "---\nid: TEST-link001\ntitle: A\n---\n\n# A\n\nSee [root](../README.md).\n",
    )
    .unwrap();
    register_raw(&vault, "README.md");

    let graph = build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.dangling_links("docs/a.md"),
        Vec::<String>::new(),
        "a source-relative destination to a registered file resolves"
    );
    assert!(
        graph
            .forward_links("docs/a.md")
            .contains(&"README.md".to_string()),
        "the forward edge names the register key: {:?}",
        graph.forward_links("docs/a.md")
    );
    assert!(
        graph
            .backlinks("README.md")
            .contains(&"docs/a.md".to_string()),
        "the link backlinks the registered node: {:?}",
        graph.backlinks("README.md")
    );

    // The very same destination without the entry is non-vault on both
    // surfaces: not resolved, and not dangling.
    unregister_raw(&vault, "README.md");
    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        !graph
            .forward_links("docs/a.md")
            .contains(&"README.md".to_string()),
        "an unregistered out-of-root destination resolves to nothing: {:?}",
        graph.forward_links("docs/a.md")
    );
    assert_eq!(
        graph.dangling_links("docs/a.md"),
        Vec::<String>::new(),
        "and it is not a dangling vault link"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_registered_node_joins_the_stem_tier() {
    let dir = temp_dir("register-stem-tier");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs/guides")).unwrap();
    fs::write(dir.join("README.md"), "# Root readme\n").unwrap();
    fs::write(
        dir.join("docs/guides/README.md"),
        "---\nid: TEST-guide01\ntitle: Guides readme\n---\n\n# Guides readme\n",
    )
    .unwrap();
    register_raw(&vault, "README.md");

    let graph = build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.resolve_unique_stem("README"),
        None,
        "a stem shared by a docs-tree document and a registered document is ambiguous"
    );
    assert_eq!(
        graph.resolve_target("README"),
        None,
        "the registered node joins the stem tier, so the shared stem binds nothing"
    );
    assert_eq!(
        graph.resolve_target("docs/guides/README.md"),
        Some("docs/guides/README.md"),
        "a path-shaped wikilink resolves its node; the markdown path link is the \
         registered file's spelling"
    );
    assert_eq!(graph.resolve_unique_stem("nothing-shares-this"), None);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_cached_graph_reversions_on_a_registered_file_change_add_and_removal() {
    let dir = temp_dir("register-fingerprint");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs")).unwrap();
    let readme = dir.join("README.md");
    fs::write(&readme, "# Front door\n").unwrap();
    register_raw(&vault, "README.md");

    let initial = build_vault_graph_cached(&vault).unwrap();
    assert_eq!(
        initial
            .nodes()
            .iter()
            .filter(|node| node.path == "README.md")
            .count(),
        1,
        "the registered file is a node: {:?}",
        initial.nodes().iter().map(|n| &n.path).collect::<Vec<_>>()
    );
    let initial_version = initial.staleness.version;

    // CHANGE: an in-place edit of a registered file re-versions and the
    // node reflects it — exactly as a tree edit does.
    fs::write(&readme, "# Front door, revised\n\n[[README]]\n").unwrap();
    let changed = build_vault_graph_cached(&vault).unwrap();
    assert_ne!(
        changed.staleness.version, initial_version,
        "a registered file edit moves the version"
    );
    let node = changed
        .nodes()
        .iter()
        .find(|node| node.path == "README.md")
        .unwrap();
    assert_eq!(node.title.as_deref(), Some("Front door, revised"));

    // ADD: a second registered file joins the scan.
    fs::create_dir_all(dir.join(".github")).unwrap();
    fs::write(
        dir.join(".github/PULL_REQUEST_TEMPLATE.md"),
        "# Pull requests\n",
    )
    .unwrap();
    register_raw(&vault, ".github/PULL_REQUEST_TEMPLATE.md");
    let added = build_vault_graph_cached(&vault).unwrap();
    assert!(
        added
            .nodes()
            .iter()
            .any(|node| node.path == ".github/PULL_REQUEST_TEMPLATE.md"),
        "an added register entry appears without a manual rebuild: {:?}",
        added.nodes().iter().map(|n| &n.path).collect::<Vec<_>>()
    );

    // REMOVAL: the file stays on disk; the entry leaves, and so does the
    // node — the file no longer re-versions anything, the register set does.
    unregister_raw(&vault, ".github/PULL_REQUEST_TEMPLATE.md");
    let removed = build_vault_graph_cached(&vault).unwrap();
    assert!(
        !removed
            .nodes()
            .iter()
            .any(|node| node.path == ".github/PULL_REQUEST_TEMPLATE.md"),
        "an unregistered file leaves the node set: {:?}",
        removed.nodes().iter().map(|n| &n.path).collect::<Vec<_>>()
    );
    assert!(
        dir.join(".github/PULL_REQUEST_TEMPLATE.md").is_file(),
        "the unmanaged file is untouched"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// A shared stem binds nothing
// ---------------------------------------------------------------------------

/// A bare stem several nodes share names none of them: the graph carries no
/// forward edge, no backlink and no inbound rewrite source, and the dangling
/// relation reports the wikilink that AMBIGUOUS-WIKILINK explains. The rule
/// is stem-tier wide — it holds for a docs-only collision exactly as for a
/// docs-plus-register one.
#[test]
fn an_ambiguous_stem_binds_no_node() {
    let graph = build_graph(&[
        (
            "docs/x/note.md".to_string(),
            "# X note\n\n[[a-doc]]\n".to_string(),
        ),
        (
            "docs/y/note.md".to_string(),
            "# Y note\n\n[[a-doc]]\n".to_string(),
        ),
        (
            "docs/a-doc.md".to_string(),
            "# A doc\n\nSee [[note]].\n".to_string(),
        ),
    ]);

    assert_eq!(
        graph.resolve_target("note"),
        None,
        "an ambiguous stem resolves to nothing"
    );
    assert_eq!(
        graph.resolve_unique_stem("note"),
        None,
        "the unique-stem probe agrees"
    );
    assert_eq!(
        graph.forward_links("docs/a-doc.md"),
        Vec::<String>::new(),
        "no edge is carried from an ambiguous wikilink"
    );
    assert_eq!(
        graph.dangling_links("docs/a-doc.md"),
        vec!["note".to_string()],
        "the dangling relation reports the unbound wikilink"
    );
    assert!(
        graph.backlinks("docs/x/note.md").is_empty()
            && graph.backlinks("docs/y/note.md").is_empty(),
        "neither candidate gains a backlink: {:?} {:?}",
        graph.backlinks("docs/x/note.md"),
        graph.backlinks("docs/y/note.md")
    );
    assert!(
        graph.inbound_files("docs/x/note.md").is_empty(),
        "no move seam sees an inbound source for an ambiguous stem: {:?}",
        graph.inbound_files("docs/x/note.md")
    );
    assert_eq!(
        graph.forward_links("docs/x/note.md"),
        vec!["docs/a-doc.md".to_string()],
        "an unambiguous wikilink still binds"
    );
}

/// The same rule when a registered document joins the tier: an existing
/// `[[README]]` that named the docs-tree file stops binding the moment a
/// root `README.md` is registered, and neither candidate gains the edge.
#[test]
fn a_registered_stem_collision_binds_no_node() {
    let dir = temp_dir("ambiguous-register-stem");
    let vault = Vault::init(&dir, "TEST").unwrap();
    fs::create_dir_all(dir.join("docs/guides")).unwrap();
    fs::write(
        dir.join("docs/guides/README.md"),
        "---\nid: TEST-guide01\ntitle: Guides readme\n---\n\n# Guides readme\n",
    )
    .unwrap();
    fs::write(dir.join("README.md"), "# Root readme\n").unwrap();
    fs::write(
        dir.join("docs/b.md"),
        "---\nid: TEST-b00001\ntitle: B\n---\n\n# B\n\nSee [[README]].\n",
    )
    .unwrap();
    register_raw(&vault, "README.md");

    let graph = build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.resolve_target("README"),
        None,
        "the shared stem binds neither candidate"
    );
    assert_eq!(
        graph.forward_links("docs/b.md"),
        Vec::<String>::new(),
        "no forward edge: {:?}",
        graph.forward_links("docs/b.md")
    );
    assert_eq!(
        graph.dangling_links("docs/b.md"),
        vec!["README".to_string()],
        "the unbound wikilink is dangling"
    );
    assert!(
        graph.backlinks("docs/guides/README.md").is_empty()
            && graph.backlinks("README.md").is_empty(),
        "neither candidate gains a backlink"
    );
    assert!(
        graph.inbound_files("docs/guides/README.md").is_empty()
            && graph.inbound_files("README.md").is_empty(),
        "no move seam binds either candidate"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A live issue owns a managed thread wherever it sits below the issues
/// root: the issues tree's `templates/` directory is ordinary content
/// (storage is `templates/` below the docs root only), so a thread that
/// followed the file out of a status directory is still masked — its
/// comment-body links never become graph edges, while the description's
/// own link does.
#[test]
fn a_managed_thread_under_the_issues_templates_directory_is_masked() {
    let dir = temp_dir("span-mask-issues-templates");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let created =
        issue::create_issue(&vault, "Template issue", Some("See [[beta-doc]].\n")).unwrap();
    let section = comment_add("", "Thread link [[ghost-doc]].", SPAN_AUTHOR, SPAN_AT, None)
        .unwrap()
        .text;
    let original = issue::issue_path_for(&vault, None, created.status, &created.id, &created.slug);
    let text = fs::read_to_string(&original).unwrap();
    fs::write(&original, format!("{text}\n{section}")).unwrap();
    let templates = vault.issues_dir().join("templates");
    fs::create_dir_all(&templates).unwrap();
    let relocated = templates.join(original.file_name().unwrap());
    fs::rename(&original, &relocated).unwrap();

    let graph = build_vault_graph(&vault).unwrap();
    let node = graph
        .nodes()
        .iter()
        .find(|node| node.id.as_deref() == Some(created.id.as_str()))
        .expect("the relocated issue is a graph node");
    let targets: Vec<&str> = node.links.iter().map(|link| link.target.as_str()).collect();
    assert_eq!(
        targets,
        vec!["beta-doc"],
        "only the description link extracts; the thread link stays out: {targets:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The inbound set includes a live self-edge
// ---------------------------------------------------------------------------

/// A document's own reference to itself is an inbound reference: a move
/// must rewrite it like any other, so `inbound_files` reports the live
/// self-edge. `backlinks` keeps its own contract and stays
/// self-exclusive — the report counts what points at the document from
/// elsewhere, while the move set is every file whose bytes must change.
#[test]
fn inbound_files_includes_a_live_self_edge() {
    let graph = build_graph(&[
        (
            "docs/selfy.md".to_string(),
            "---\nid: NASK-self01\ntype: doc\ntitle: Selfy\n---\n\n## Related\n\n- [[selfy]]\n"
                .to_string(),
        ),
        (
            "docs/other.md".to_string(),
            "---\nid: NASK-other1\ntype: doc\ntitle: Other\n---\n\nSee [[selfy]].\n".to_string(),
        ),
    ]);

    assert_eq!(
        graph.inbound_files("docs/selfy.md"),
        vec!["docs/other.md".to_string(), "docs/selfy.md".to_string()],
        "the moved document joins its own inbound set"
    );
    assert!(
        !graph
            .backlinks("docs/selfy.md")
            .contains(&"docs/selfy.md".to_string()),
        "backlinks stays self-exclusive: {:?}",
        graph.backlinks("docs/selfy.md")
    );
    assert!(
        graph.inbound_files("docs/other.md").is_empty(),
        "a document nobody references has an empty inbound set: {:?}",
        graph.inbound_files("docs/other.md")
    );
}

// ---------------------------------------------------------------------------
// Masked-span references: the scan's protected-candidate source
// ---------------------------------------------------------------------------

/// A managed `## Comments` span is masked out of the graph's edges, but its
/// references are not thrown away: the node retains them, so a move can
/// narrow its protected account to the files that actually carry one
/// instead of reading every node.
#[test]
fn the_masked_span_references_are_retained_on_the_node() {
    let dir = temp_dir("span-masked-retained");
    let vault = Vault::init(&dir, "TEST").unwrap();
    managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let alpha = managed_doc_with_comment(
        &vault,
        "Alpha Doc",
        "# Alpha Doc\n\nA body link to [[ghost-doc]].\n",
        "See [[beta-doc]], [beta](docs/beta-doc.md) and [[ghost-doc]].",
    );

    let graph = build_vault_graph(&vault).unwrap();
    let node = graph
        .nodes()
        .iter()
        .find(|node| node.path == alpha)
        .expect("alpha node present");
    assert_eq!(
        node.links
            .iter()
            .map(|link| link.target.as_str())
            .collect::<Vec<_>>(),
        vec!["ghost-doc"],
        "the graph still extracts the body link alone"
    );
    assert_eq!(
        node.masked_links
            .iter()
            .map(|link| link.target.as_str())
            .collect::<Vec<_>>(),
        vec!["beta-doc", "ghost-doc"],
        "the span's wikilinks are retained, in document order"
    );
    assert_eq!(
        node.masked_markdown_links
            .iter()
            .map(|link| link.uri.as_str())
            .collect::<Vec<_>>(),
        vec!["docs/beta-doc.md"],
        "the span's markdown links are retained too"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The scan aggregates the candidates: the graph names exactly the nodes
/// whose managed span carries a reference that names the queried path, and
/// nothing else.
#[test]
fn the_graph_aggregates_the_protected_candidates() {
    let dir = temp_dir("span-masked-candidates");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let beta = managed_doc_with_comment(&vault, "Beta Doc", "# Beta Doc\n", "no links here");
    let stem_linker =
        managed_doc_with_comment(&vault, "Stem Linker", "# Stem\n", "See [[beta-doc]].");
    let path_linker =
        managed_doc_with_comment(&vault, "Path Linker", "# Path\n", "See [[docs/beta-doc]].");
    // A body reference reaches the graph's own inbound set; it is not a
    // masked candidate.
    let body_linker = managed_doc_with_comment(
        &vault,
        "Body Linker",
        "# Body\n\nSee [[beta-doc]].\n",
        "no links here",
    );
    // A span that names something else is not this move's candidate.
    managed_doc_with_comment(
        &vault,
        "Other Linker",
        "# Other\n",
        "See [[somebody-else]].",
    );

    let graph = build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.protected_candidates(&beta),
        vec![path_linker, stem_linker],
        "the candidates are the span-referencing nodes, path-sorted"
    );
    assert!(
        !graph.protected_candidates(&beta).contains(&body_linker),
        "a body-only reference is not a masked candidate"
    );
    assert!(
        graph.protected_candidates("docs/absent.md").is_empty(),
        "a path nobody names has no candidates"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Target-path projection: a path inside the vault becomes its
/// `/`-separated vault-relative spelling; a path outside the vault is
/// emitted as given (the out-of-vault exception).
#[test]
fn vault_relative_path_projects_inside_and_passes_outside_through() {
    let dir = temp_dir("vault-relative-path");
    let vault = plain_vault(&dir);
    let inside = dir.join("docs").join("nested").join("note.md");
    assert_eq!(vault_relative_path(&vault, &inside), "docs/nested/note.md");
    let outside = dir.parent().unwrap().join("outside-note.md");
    assert_eq!(
        vault_relative_path(&vault, &outside),
        outside.to_string_lossy()
    );
    fs::remove_dir_all(&dir).ok();
}
