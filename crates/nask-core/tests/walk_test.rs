// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Canonical markdown-walk convergence.
//!
//! Contract: the graph scan, the index walk, and the doc listing share
//! ONE exclusion rule — hidden entries (a leading `.`) are never
//! content, while a visible `templates/` directory IS content. The
//! three surfaces must return the same file set for the same vault, so
//! a file can never be a graph node, an indexed document, and a listed
//! doc in disagreeing combinations.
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
use nask_core::graph::scan_vault;
use nask_core::index;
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

/// The divergence cases plus a visible control, all asserted consistent:
/// `docs/templates/t.md` (included), `docs/.hidden/h.md` (excluded),
/// `docs/.archive/a.md` (excluded), the hidden dot-file `docs/.draft.md`
/// (excluded), `docs/plain.md` (included), and a valid issue file.
fn build_walk_vault(dir: &Path) -> Vault {
    let vault = Vault::init(dir, "NASK").expect("init vault");
    fs::create_dir_all(dir.join("docs/templates")).unwrap();
    fs::create_dir_all(dir.join("docs/.hidden")).unwrap();
    fs::create_dir_all(dir.join("docs/.archive")).unwrap();
    fs::create_dir_all(dir.join("issues/open")).unwrap();
    fs::write(dir.join("docs/plain.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/templates/t.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/.hidden/h.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/.archive/a.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("docs/.draft.md"), DOC_TEMPLATE).unwrap();
    fs::write(dir.join("issues/open/NASK-ab12cd-t.md"), ISSUE_TEMPLATE).unwrap();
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
    index::markdown_files(dir)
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

/// The canonical docs set: hidden entries excluded, `templates/` included.
fn canonical_docs() -> BTreeSet<String> {
    [
        "docs/plain.md".to_string(),
        "docs/templates/t.md".to_string(),
    ]
    .into_iter()
    .collect()
}

/// The canonical issues set: every visible `.md` under the issues tree.
fn canonical_issues() -> BTreeSet<String> {
    ["issues/open/NASK-ab12cd-t.md".to_string()]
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
            keys.contains("docs/templates/t.md"),
            "{surface} must include docs/templates/t.md: {keys:?}"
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

    let index_paths: Vec<String> = index::markdown_files(&vault.docs_dir())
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

#[test]
fn index_build_indexes_templates_and_skips_hidden_entries() {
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
        paths.contains("docs/templates/t.md"),
        "templates hit: {paths:?}"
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
