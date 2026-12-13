// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The containment guard's route parity: an explicit `--path` destination,
//! a derived placement base (including the research-note category
//! subpath) and an import relocation target all resolve through one
//! component walk and one canonical-prefix assertion.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::{Path, PathBuf};

use nask_core::doc::{self, CreatedDoc, DocError};
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-placement-guard-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    Vault::init(&dir, "NASK").unwrap()
}

fn config_text(vault: &Vault) -> String {
    fs::read_to_string(vault.root.join(".nask/nask.yaml")).unwrap()
}

fn append_config(vault: &Vault, block: &str) {
    let mut text = config_text(vault);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(block);
    fs::write(vault.root.join(".nask/nask.yaml"), text).unwrap();
}

fn gating_annotations() -> Vec<nask_core::tool_filter::ToolAnnotation> {
    [("read", false), ("edit", true), ("config_set", false)]
        .into_iter()
        .map(
            |(name, destructive)| nask_core::tool_filter::ToolAnnotation {
                name: name.to_string(),
                destructive,
            },
        )
        .collect()
}

fn create_derived(vault: &Vault, doc_type: &str, title: &str) -> Result<CreatedDoc, DocError> {
    doc::create_doc_with_destination(
        vault,
        doc_type,
        title,
        None,
        None,
        &[],
        None,
        &gating_annotations(),
    )
}

fn create_named(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    path: &str,
) -> Result<CreatedDoc, DocError> {
    doc::create_doc_with_destination(
        vault,
        doc_type,
        title,
        None,
        None,
        &[],
        Some(path),
        &gating_annotations(),
    )
}

/// A foreign file at `docs/<relative>` typed `doc_type`, ready to import.
fn foreign_doc(vault: &Vault, relative: &str, doc_type: &str) -> PathBuf {
    let path = vault.docs_dir().join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(
        &path,
        format!("---\ntype: {doc_type}\ntitle: Foreign\n---\n\n# Foreign\n\nBody.\n"),
    )
    .unwrap();
    path
}

fn assert_refused(error: &DocError, clause: &str) {
    let message = error.to_string();
    assert!(
        message.contains(clause),
        "the refusal carries the `{clause}` clause: {message}"
    );
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[cfg(unix)]
fn outside_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-placement-outside-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// ---------------------------------------------------------------------------
// T1/T8: a base that escapes the docs root refuses both writes.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_placement_base_that_escapes_the_docs_root_refuses_create_and_import() {
    let vault = init_vault("escape-base");
    let outside = outside_dir("escape-base");
    append_config(&vault, "doc_types:\n  doc:\n    dir: knowledge\n");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    link(&outside, &vault.docs_dir().join("knowledge"));

    let error = create_derived(&vault, "doc", "Escaped").expect_err("the derived base escapes");
    assert_refused(&error, "symlinked component");
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "no bytes land outside the docs root"
    );

    let foreign = foreign_doc(&vault, "foreign-escape.md", "doc");
    let error = doc::import_doc(&vault, &foreign, false).expect_err("the relocation escapes");
    assert_refused(&error, "symlinked component");
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "the import writes no outside bytes"
    );

    // The explicit route refuses the same destination with the same clause.
    let error = create_named(&vault, "doc", "Named", "docs/knowledge/named.md")
        .expect_err("the explicit route refuses the same link");
    assert_refused(&error, "symlinked component");
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
}

// ---------------------------------------------------------------------------
// T2/T3/T4/T5: the link's destination does not matter — the entry does.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_link_to_an_in_root_directory_is_refused_on_every_route() {
    let vault = init_vault("in-root-link");
    fs::create_dir_all(vault.root.join("docs/reference")).unwrap();
    append_config(&vault, "doc_types:\n  doc:\n    dir: knowledge\n");
    link(
        &vault.root.join("docs/reference"),
        &vault.docs_dir().join("knowledge"),
    );

    let error =
        create_derived(&vault, "doc", "Alias").expect_err("a link inside the root is a link");
    assert_refused(&error, "symlinked component");
    assert!(!vault.root.join("docs/reference/alias.md").exists());

    let error = create_named(&vault, "doc", "Alias", "docs/knowledge/alias.md")
        .expect_err("the explicit route refuses it too");
    assert_refused(&error, "symlinked component");
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_dangling_link_and_a_link_to_a_file_are_named_refusals() {
    let vault = init_vault("dangling-link");
    append_config(&vault, "doc_types:\n  doc:\n    dir: knowledge\n");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    link(
        &vault.root.join("docs/missing"),
        &vault.docs_dir().join("knowledge"),
    );

    let error = create_derived(&vault, "doc", "Dangling").expect_err("a dangling link is a link");
    assert_refused(&error, "symlinked component");

    fs::remove_file(vault.docs_dir().join("knowledge")).unwrap();
    fs::write(vault.root.join("docs/afile"), "not a directory\n").unwrap();
    link(
        &vault.root.join("docs/afile"),
        &vault.docs_dir().join("knowledge"),
    );
    let error = create_derived(&vault, "doc", "File").expect_err("a link to a file is a link");
    assert_refused(&error, "symlinked component");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// T6: a link above the base is refused by the same walk.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn an_intermediate_link_above_the_base_is_refused() {
    let vault = init_vault("intermediate-link");
    let outside = outside_dir("intermediate-link");
    append_config(&vault, "doc_types:\n  doc:\n    dir: a/b\n");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    link(&outside, &vault.docs_dir().join("a"));

    let error = create_derived(&vault, "doc", "Deep").expect_err("the intermediate link escapes");
    assert_refused(&error, "symlinked component");
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    let error = create_named(&vault, "doc", "Deep", "docs/a/b/deep.md")
        .expect_err("the explicit route refuses it too");
    assert_refused(&error, "symlinked component");
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
}

// ---------------------------------------------------------------------------
// T10: a case-variant spelling names no new path.
// ---------------------------------------------------------------------------

#[test]
fn a_case_variant_placement_base_is_refused() {
    let vault = init_vault("case-variant");
    fs::create_dir_all(vault.root.join("docs/knowledge")).unwrap();
    append_config(&vault, "doc_types:\n  doc:\n    dir: KNOWLEDGE\n");

    let error =
        create_derived(&vault, "doc", "Case").expect_err("a case variant names no new path");
    assert_refused(&error, "differs only by ASCII case");
    assert!(!vault.root.join("docs/KNOWLEDGE").exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// T11: a symlinked docs root, and an external document store.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_docs_root_symlink_inside_the_vault_is_the_derived_route_root() {
    let vault = init_vault("linked-docs");
    let _ = fs::remove_dir_all(vault.docs_dir());
    fs::create_dir_all(vault.root.join("notes")).unwrap();
    link(&vault.root.join("notes"), &vault.root.join("docs"));

    // The derived route's containment root is the docs root itself, so a
    // link at `docs` is the configured store, not an escape.
    let created = create_derived(&vault, "doc", "Linked Root").expect("the docs root is the store");
    assert!(
        created.doc.path.starts_with(vault.root.join("notes")),
        "the doc lands in the resolved docs root: {}",
        created.doc.path.display()
    );
    assert!(created.key.starts_with("notes/"));

    // The explicit route's root is the vault, so the same link is refused.
    let error = create_named(&vault, "doc", "Explicit", "docs/explicit.md")
        .expect_err("the explicit route refuses the linked docs root");
    assert_refused(&error, "symlinked component");
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_docs_root_outside_the_vault_refuses_before_writing() {
    let vault = init_vault("external-docs");
    let outside = outside_dir("external-docs");
    let _ = fs::remove_dir_all(vault.docs_dir());
    link(&outside, &vault.root.join("docs"));

    let error =
        create_derived(&vault, "doc", "External").expect_err("an external store is refused");
    assert_refused(&error, "external document store");
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "nothing is written to the external store"
    );
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
}

// ---------------------------------------------------------------------------
// The vault root spelled through a link: one create, no leftover.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_vault_root_spelled_through_a_link_creates_once_with_no_leftover() {
    let real = temp_dir("linked-vault-real");
    let vault = Vault::init(&real, "NASK").unwrap();
    let link_root = real.with_file_name(format!(
        "nask-placement-guard-linked-vault-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&link_root);
    link(&real, &link_root);
    let linked = Vault::discover(&link_root).unwrap();
    append_config(&linked, "doc_types:\n  doc:\n    dir: reference\n");

    let created = create_derived(&linked, "doc", "Through the Link").expect("the create succeeds");
    assert!(
        !created.key.is_empty(),
        "the key is derived before the write, so the create reports one"
    );
    let files: Vec<PathBuf> = fs::read_dir(linked.docs_dir().join("reference"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "exactly one document is created: {files:?}");

    fs::remove_file(&link_root).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The research-note category subpath runs through the same guard.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_link_at_the_research_category_subpath_is_refused() {
    let vault = init_vault("research-category-link");
    let outside = outside_dir("research-category-link");
    fs::create_dir_all(vault.root.join("docs/research")).unwrap();
    link(&outside, &vault.root.join("docs/research/infra"));

    let error = doc::create_doc_with_destination(
        &vault,
        "research-note",
        "Category Link",
        None,
        Some("infra"),
        &[],
        None,
        &gating_annotations(),
    )
    .expect_err("the category subpath is part of the guarded base");
    assert_refused(&error, "symlinked component");
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
}
