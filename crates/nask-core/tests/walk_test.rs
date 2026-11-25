// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Canonical markdown-walk convergence.
//!
//! Contract: the graph scan, the index walk, and the doc listing share
//! ONE entry predicate. A hidden entry (a leading `.`) is never content,
//! and a path inside one of the resolver's storage trees (the shared
//! storage predicate) is skipped — a `templates` directory under the
//! docs root, `docs/.trash`, `issues/.archive`, and the vault-root
//! `.nask/`/`.git/` trees. The three surfaces must return the same file
//! set for the same vault, so a file can never be a graph node, an
//! indexed document, and a listed doc in disagreeing combinations.
//! `templates` elsewhere is ordinary path text: an issues-tree
//! `templates/` directory is content, and a repository-root
//! `templates/x.md` may be a managed document.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
// tests keep calling the deprecated search() API, matching index_test.rs
#![allow(deprecated)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use nask_core::doc;
use nask_core::graph::{build_vault_graph, scan_vault};
use nask_core::index;
use nask_core::target;
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-walk-test-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

const DOC_TEMPLATE: &str = "---\nid: \"NASK-doc001\"\ntype: \"doc\"\ntitle: \"D\"\ncreated: \"2026-09-14T00:00:00Z\"\nupdated: \"2026-09-14T00:00:00Z\"\n---\n\n# D\n\nZebra body.\n";

const ISSUE_TEMPLATE: &str = "---\nid: \"NASK-ab12cd\"\ntitle: \"T\"\ntype: \"task\"\nstatus: open\npriority: PriorityUnassigned\ncreated_at: \"2026-09-14T00:00:00Z\"\nupdated_at: \"2026-09-14T00:00:00Z\"\n---\n\n# T\n\nZebra issue body.\n";

const ISSUES_TEMPLATES_FILE: &str = "---\nid: \"NASK-it0001\"\ntitle: \"IT\"\ntype: \"task\"\nstatus: open\npriority: PriorityUnassigned\ncreated_at: \"2026-09-14T00:00:00Z\"\nupdated_at: \"2026-09-14T00:00:00Z\"\n---\n\n# IT\n\nZebra issue body.\n";

/// The exclusion cases plus a visible control, all asserted consistent:
/// `docs/templates/t.md` (excluded — storage under the docs root),
/// `docs/.hidden/h.md` (excluded), `docs/.archive/a.md` (excluded), the
/// hidden dot-file `docs/.draft.md` (excluded), `docs/plain.md`
/// (included), a valid issue file, and `issues/templates/it.md` — a
/// `templates` directory outside the docs root, which is ordinary content.
fn build_walk_vault(dir: &Path) -> Vault {
    let vault = Vault::init(dir, "NASK").expect("init vault");
    fs::create_dir_all(dir.join("docs/templates")).unwrap();
    fs::create_dir_all(dir.join("docs/.hidden")).unwrap();
    fs::create_dir_all(dir.join("docs/.archive")).unwrap();
    fs::create_dir_all(dir.join("issues/open")).unwrap();
    fs::create_dir_all(dir.join("issues/templates")).unwrap();
    fs::write(dir.join("docs/plain.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/templates/t.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/.hidden/h.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/.archive/a.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/.draft.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("issues/open/NASK-ab12cd-t.md"), ISSUE_TEMPLATE).unwrap();
    fs::write(
        dir.join("issues/templates/NASK-it0001-it.md"),
        ISSUES_TEMPLATES_FILE,
    )
    .unwrap();
    vault
}

/// `path` relative to the vault root, `/`-normalized.
fn relative(vault: &Vault, path: &Path) -> String {
    path.strip_prefix(&vault.root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The vault-relative keys of the graph content walk under `prefix`.
fn graph_keys(vault: &Vault, prefix: &str) -> BTreeSet<String> {
    scan_vault(vault)
        .expect("graph scan")
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| path.starts_with(&format!("{prefix}/")))
        .collect()
}

/// The vault-relative keys of the index walk for one root directory.
fn index_keys(vault: &Vault, dir: &Path) -> BTreeSet<String> {
    index::markdown_files(vault, dir)
        .expect("index walk")
        .into_iter()
        .map(|path| relative(vault, &path))
        .collect()
}

/// The vault-relative keys of the doc listing (typed docs + unimported
/// + unparseable files — the walk itself, not its classification).
fn doc_keys(vault: &Vault) -> BTreeSet<String> {
    let report = doc::list_docs(vault, None).expect("doc listing");
    report
        .docs
        .iter()
        .map(|entry| relative(vault, &entry.path))
        .chain(
            report
                .unimported
                .iter()
                .map(|entry| relative(vault, &entry.path)),
        )
        .chain(report.errors.iter().map(|(path, _)| relative(vault, path)))
        .collect()
}

/// The canonical docs set: hidden entries and `templates/` excluded.
fn canonical_docs() -> BTreeSet<String> {
    ["docs/plain.md".to_string()].into_iter().collect()
}

/// The canonical issues set: every visible `.md` under the issues tree,
/// a `templates/` directory outside the docs root included.
fn canonical_issues() -> BTreeSet<String> {
    [
        "issues/open/NASK-ab12cd-t.md".to_string(),
        "issues/templates/NASK-it0001-it.md".to_string(),
    ]
    .into_iter()
    .collect()
}

#[test]
fn graph_index_and_doc_walks_return_the_same_file_set() {
    let dir = temp_dir("converge");
    let vault = build_walk_vault(&dir);

    // Docs: graph, index, and the doc listing converge on the same set.
    assert_eq!(graph_keys(&vault, "docs"), canonical_docs(), "graph walk");
    assert_eq!(doc_keys(&vault), canonical_docs(), "doc walk");
    assert_eq!(
        index_keys(&vault, &vault.docs_dir()),
        canonical_docs(),
        "index walk"
    );
    // Issues: graph and index converge on the same set.
    assert_eq!(
        graph_keys(&vault, "issues"),
        canonical_issues(),
        "graph issues walk"
    );
    assert_eq!(
        index_keys(&vault, &vault.issues_dir()),
        canonical_issues(),
        "index issues walk"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn previous_divergences_behave_per_the_ruling() {
    let dir = temp_dir("divergences");
    let vault = build_walk_vault(&dir);

    let surfaces: [(&str, BTreeSet<String>); 3] = [
        ("graph", graph_keys(&vault, "docs")),
        ("index", index_keys(&vault, &vault.docs_dir())),
        ("doc", doc_keys(&vault)),
    ];
    for (surface, keys) in surfaces {
        assert!(
            !keys.contains("docs/templates/t.md"),
            "{surface} must exclude docs/templates/t.md: {keys:?}"
        );
        assert!(
            !keys.contains("docs/.hidden/h.md"),
            "{surface} must exclude docs/.hidden/h.md: {keys:?}"
        );
        assert!(
            !keys.contains("docs/.archive/a.md"),
            "{surface} must exclude docs/.archive/a.md: {keys:?}"
        );
        assert!(
            !keys.contains("docs/.draft.md"),
            "{surface} must exclude the hidden dot-file: {keys:?}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

/// The shared walker returns `read_dir` order; every surface still
/// normalizes: `markdown_files` is path-sorted and `scan_vault` is
/// key-sorted.
#[test]
fn shared_walk_keeps_sorted_surface_order() {
    let dir = temp_dir("order");
    let vault = build_walk_vault(&dir);

    let index_paths: Vec<String> = index::markdown_files(&vault, &vault.docs_dir())
        .expect("index walk")
        .iter()
        .map(|path| relative(&vault, path))
        .collect();
    let mut sorted = index_paths.clone();
    sorted.sort();
    assert_eq!(index_paths, sorted, "markdown_files stays path-sorted");

    let graph_paths: Vec<String> = scan_vault(&vault)
        .expect("graph scan")
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let mut sorted = graph_paths.clone();
    sorted.sort();
    assert_eq!(graph_paths, sorted, "scan_vault stays key-sorted");
    fs::remove_dir_all(&dir).ok();
}

/// The templates rule is root-qualified: a `templates` directory under the
/// docs root is storage on every surface, while the same directory under
/// the issues root is ordinary content — listed, indexed and served.
#[test]
fn the_templates_rule_is_root_qualified() {
    let dir = temp_dir("templates-root-qualified");
    let vault = build_walk_vault(&dir);

    let refused = target::resolve(&vault, "docs/templates/t.md").unwrap_err();
    assert!(
        refused.to_string().contains("templates"),
        "the resolver names the storage component: {refused}"
    );
    assert!(
        target::resolve(&vault, "issues/templates/NASK-it0001-it.md").is_ok(),
        "the issues tree's templates directory is ordinary path text"
    );

    let graph = build_vault_graph(&vault).unwrap();
    let nodes: Vec<&str> = graph
        .nodes()
        .iter()
        .map(|node| node.path.as_str())
        .collect();
    assert!(
        !nodes.iter().any(|path| path.starts_with("docs/templates/")),
        "no docs-tree template file is a graph node: {nodes:?}"
    );
    assert!(
        nodes.contains(&"issues/templates/NASK-it0001-it.md"),
        "the issues-tree template file is a graph node: {nodes:?}"
    );

    let listing = doc::list_docs(&vault, None).unwrap();
    let listed: Vec<String> = listing
        .docs
        .iter()
        .map(|entry| relative(&vault, &entry.path))
        .chain(
            listing
                .unimported
                .iter()
                .map(|entry| relative(&vault, &entry.path)),
        )
        .chain(
            listing
                .errors
                .iter()
                .map(|(path, _)| relative(&vault, path)),
        )
        .collect();
    assert!(
        !listed
            .iter()
            .any(|path| path.starts_with("docs/templates/")),
        "the listing serves no docs-tree template file: {listed:?}"
    );

    // The issues listing reads the same walk, so the issues-tree template
    // file is a live issue row.
    let issues = nask_core::issue::list_issues(&vault).expect("issue listing");
    assert!(
        issues.iter().any(|issue| issue.id == "NASK-it0001"),
        "the issues listing serves the issues-tree template file: {issues:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The register's membership rule follows the resolver's storage set: a
/// hand-written key naming a file inside a storage tree declares an entry
/// the resolver refuses, so it may join no surface either — the listing,
/// the index and the graph stay blind to a file `read` and `edit` reject.
#[test]
fn a_register_key_inside_a_storage_tree_joins_no_surface() {
    let dir = temp_dir("register-storage-key");
    let vault = Vault::init(&dir, "NASK").expect("init vault");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/x.md"), "# Git internals\n\nzebra\n").unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  .git/x.md: raw\n");
    fs::write(&config_path, config).unwrap();

    assert!(
        target::resolve(&vault, ".git/x.md").is_err(),
        "the resolver refuses a vault-internals path outright"
    );
    assert!(
        doc_keys(&vault).is_empty(),
        "the listing serves nothing: {:?}",
        doc_keys(&vault)
    );
    assert!(
        index_keys(&vault, &vault.docs_dir()).is_empty(),
        "the docs walk serves nothing: {:?}",
        index_keys(&vault, &vault.docs_dir())
    );
    let graph = build_vault_graph(&vault).unwrap();
    assert!(
        graph.nodes().is_empty(),
        "no node is built: {:?}",
        graph
            .nodes()
            .iter()
            .map(|node| &node.path)
            .collect::<Vec<_>>()
    );
    fs::remove_dir_all(&dir).ok();
}

/// `templates` is storage only under the docs root: a repository-root
/// `templates/x.md` is ordinary path text, so a register key naming it is a
/// served document on every surface — and `.github/` stays registerable
/// while `.git/` does not.
#[test]
fn a_root_templates_register_key_is_served() {
    let dir = temp_dir("register-root-templates");
    let vault = Vault::init(&dir, "NASK").expect("init vault");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("templates")).unwrap();
    fs::create_dir_all(dir.join(".github")).unwrap();
    fs::write(
        dir.join("templates/x.md"),
        "# Root template\n\nzebra prose\n",
    )
    .unwrap();
    fs::write(
        dir.join(".github/PULL_REQUEST_TEMPLATE.md"),
        "# Pull requests\n\nnarwhal prose\n",
    )
    .unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str(
        "managed_paths:\n  templates/x.md: raw\n  .github/PULL_REQUEST_TEMPLATE.md: raw\n",
    );
    fs::write(&config_path, config).unwrap();

    assert!(
        target::resolve(&vault, "templates/x.md").is_ok(),
        "a repository-root templates file is ordinary path text"
    );
    let listing = doc::list_docs(&vault, None).unwrap();
    let listed: BTreeSet<String> = listing
        .docs
        .iter()
        .map(|entry| relative(&vault, &entry.path))
        .collect();
    assert_eq!(
        listed,
        BTreeSet::from([
            ".github/PULL_REQUEST_TEMPLATE.md".to_string(),
            "templates/x.md".to_string(),
        ]),
        "both register entries are served as docs"
    );

    index::build(&vault).expect("index build");
    let index = index::Index::open(&vault).expect("open").expect("built");
    let zebra: BTreeSet<String> = index
        .search("zebra", None, None, 20)
        .expect("search")
        .iter()
        .map(|hit| hit.path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        zebra,
        BTreeSet::from(["templates/x.md".to_string()]),
        "the root templates file is indexed"
    );
    let narwhal: BTreeSet<String> = index
        .search("narwhal", None, None, 20)
        .expect("search")
        .iter()
        .map(|hit| hit.path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        narwhal,
        BTreeSet::from([".github/PULL_REQUEST_TEMPLATE.md".to_string()]),
        ".github stays registerable"
    );

    let graph = build_vault_graph(&vault).unwrap();
    let nodes: BTreeSet<&str> = graph
        .nodes()
        .iter()
        .map(|node| node.path.as_str())
        .collect();
    assert_eq!(
        nodes,
        BTreeSet::from(["templates/x.md", ".github/PULL_REQUEST_TEMPLATE.md"]),
        "both entries are graph nodes"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn index_build_skips_storage_and_hidden_entries() {
    let dir = temp_dir("index-build");
    let vault = build_walk_vault(&dir);
    index::build(&vault).expect("index build");
    let index = index::Index::open(&vault).expect("open").expect("built");
    let hits = index.search("zebra", None, None, 20).expect("search");
    let paths: BTreeSet<String> = hits
        .iter()
        .map(|hit| hit.path.to_string_lossy().replace('\\', "/"))
        .collect();

    assert!(paths.contains("docs/plain.md"), "control hit: {paths:?}");
    assert!(
        !paths.iter().any(|path| path.starts_with("docs/templates/")),
        "no docs-tree template file is indexed: {paths:?}"
    );
    assert!(
        paths.contains("issues/templates/NASK-it0001-it.md"),
        "the issues-tree template file is indexed: {paths:?}"
    );
    assert!(
        !paths.iter().any(|path| path.contains(".hidden")),
        "hidden entries must not be indexed: {paths:?}"
    );
    assert!(
        !paths.iter().any(|path| path.contains(".archive")),
        "archive entries must not be indexed: {paths:?}"
    );
    assert!(
        !paths.iter().any(|path| path.contains(".draft")),
        "hidden files must not be indexed: {paths:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The walk's filesystem-canonicalisation class: the comparison forms are
/// built a constant number of times per walk, never once per entry, so the
/// cost of a freshness check stays linear in ENTRIES (one stat each), not
/// in canonicalisation probes. Ten times the files is the same count — a
/// deterministic complexity signal rather than a wall-clock budget.
#[test]
fn the_walk_and_the_fingerprint_build_their_comparison_forms_once() {
    use nask_core::vault::canonical_probe;

    let mut walk_counts = Vec::new();
    let mut fingerprint_counts = Vec::new();
    for files in [4usize, 40] {
        let dir = temp_dir(&format!("cost-{files}"));
        let vault = Vault::init(&dir, "NASK").expect("init vault");
        fs::create_dir_all(vault.docs_dir()).unwrap();
        for index in 0..files {
            fs::write(
                vault.docs_dir().join(format!("doc-{index:03}.md")),
                DOC_TEMPLATE,
            )
            .unwrap();
        }
        index::build(&vault).expect("index build");

        canonical_probe::reset();
        let walked = index::markdown_files(&vault, &vault.docs_dir()).expect("walk");
        walk_counts.push((files, walked.len(), canonical_probe::count()));

        canonical_probe::reset();
        let stale = index::needs_rebuild(&vault);
        fingerprint_counts.push((files, stale, canonical_probe::count()));
        fs::remove_dir_all(&dir).ok();
    }

    assert_eq!((walk_counts[0].1, walk_counts[1].1), (4, 40));
    assert_eq!(
        walk_counts[0].2, walk_counts[1].2,
        "the walk's comparison-form count must not grow with the tree: {walk_counts:?}"
    );
    assert!(
        walk_counts[1].2 <= 8,
        "one walk builds a handful of forms, not one per file: {walk_counts:?}"
    );

    assert_eq!(
        (fingerprint_counts[0].1, fingerprint_counts[1].1),
        (false, false)
    );
    assert_eq!(
        fingerprint_counts[0].2, fingerprint_counts[1].2,
        "the fingerprint's comparison-form count must not grow with the tree: {fingerprint_counts:?}"
    );
    assert!(
        fingerprint_counts[1].2 <= 16,
        "one fingerprint builds a handful of forms, not one per file: {fingerprint_counts:?}"
    );
}
