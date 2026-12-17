// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The nested link-form fixture: one source file three directory levels
//! below the content root, exercised against every stored form.
//!
//! Depth is load-bearing: the parent-relative forms (`../parent.md`,
//! `../../../top.md`) are only in scope from a nested source — at the
//! content root such destinations normalise outside the content roots
//! and classify non-vault, so a shallower fixture would skip them
//! silently while still passing.
//!
//! The fixture is built in a temporary vault rather than checked in,
//! because the stored legacy forms below are deliberately broken links
//! and the repository's markdown hook scans every checked-in `.md`.
//!
//! Layout (vault-relative), source at `docs/knowledge/alpha/beta/source.md`:
//!
//! ```text
//! docs/
//!   top.md                              ../../../top.md
//!   knowledge/
//!     alpha/
//!       parent.md                       ../parent.md
//!       beta/
//!         source.md                     (the source)
//!         sibling.md                    ./sibling.md
//!         nested/
//!           leaf.md                     ./nested/leaf.md
//! ```
//!
//! What it asserts: the writers emit exactly those canonical forms (and
//! satisfy the editor-resolution rule — joining the destination to the
//! source directory normalises to the target); a bare file-stem input is
//! rejected; the vault-root form is accepted as input but never emitted;
//! and a stored root-form or stem-form destination is reported by lint
//! with the corrected relative path rather than silently resolving.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::{Component, Path, PathBuf};

use nask_core::element_ops::{ElementOp, LinkAddOp, RelatedAddOp};
use nask_core::lint::{
    BlockParserMode, Finding, LintInput, Severity, lint_context, lint_file, vault_markdown_rules,
};
use nask_core::unified::{self, UnifiedReadOptions};
use nask_core::vault::Vault;

/// The nested source: three directory levels below `docs/`.
const SOURCE_REL: &str = "docs/knowledge/alpha/beta/source.md";

/// A schema-conformant `doc`-type body carrying the required sections.
fn doc_text(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntype: doc\ntitle: {title}\ncreated: now\nupdated: now\n---\n\n\
         # {title}\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n\
         ## Related\n\n"
    )
}

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-nested-forms-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "TEST").expect("vault init")
}

fn write_doc(vault: &Vault, rel_path: &str, id: &str, title: &str) -> PathBuf {
    let path = vault.root.join(rel_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, doc_text(id, title)).unwrap();
    path
}

/// The three-level fixture: the source plus one target per link form.
fn nested_vault(name: &str) -> (Vault, PathBuf) {
    let vault = temp_vault(name);
    let source = write_doc(&vault, SOURCE_REL, "TEST-src001", "Source");
    write_doc(
        &vault,
        "docs/knowledge/alpha/beta/sibling.md",
        "TEST-sib001",
        "Sibling",
    );
    write_doc(
        &vault,
        "docs/knowledge/alpha/beta/nested/leaf.md",
        "TEST-leaf01",
        "Leaf",
    );
    write_doc(
        &vault,
        "docs/knowledge/alpha/parent.md",
        "TEST-par001",
        "Parent",
    );
    write_doc(&vault, "docs/top.md", "TEST-top001", "Top");
    (vault, source)
}

fn read_version(vault: &Vault, target: &str) -> String {
    unified::read(vault, target, UnifiedReadOptions::default())
        .expect("read")
        .version
        .clone()
}

fn apply(vault: &Vault, target: &str, ops: &[ElementOp]) -> unified::ElementEditOutcome {
    let version = read_version(vault, target);
    unified::edit_elements(vault, target, &version, ops, false, false).expect("edit applies")
}

fn try_apply(
    vault: &Vault,
    target: &str,
    ops: &[ElementOp],
) -> Result<unified::ElementEditOutcome, unified::UnifiedEditError> {
    let version = read_version(vault, target);
    unified::edit_elements(vault, target, &version, ops, false, false)
}

/// Normalise a path lexically the way an editor resolves a relative
/// destination (`a/./b` → `a/b`; `a/../b` → `b`).
fn normalize_lexically(path: &Path) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::Normal(part) => segments.push(part.to_str()?),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(segments.join("/"))
}

/// The editor-resolution rule: joining the destination's path part to the
/// source file's directory must normalise to the target path.
fn assert_resolves_file_relative(source_rel: &str, destination: &str, target_rel: &str) {
    let path_part = destination.split('#').next().unwrap_or(destination);
    let joined = Path::new(source_rel).parent().unwrap().join(path_part);
    assert_eq!(
        normalize_lexically(&joined),
        Some(target_rel.to_string()),
        "{destination:?} written from {source_rel:?} must resolve to {target_rel:?}"
    );
}

fn lint_findings(vault: &Vault, path: &Path) -> Vec<Finding> {
    let schema = nask_core::schema::builtin_schema();
    let rules = vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) =
        lint_context(vault).expect("lint context");
    let input = LintInput {
        vault,
        placement: nask_core::config::PlacementTable::load(vault),
        register: nask_core::target::RegisterSnapshot::load(vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().expect("doc sections config"),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: BlockParserMode::Heuristic,
    };
    lint_file(&input, path).expect("lint file").findings
}

fn markdown_link_findings(vault: &Vault, path: &Path) -> Vec<Finding> {
    lint_findings(vault, path)
        .into_iter()
        .filter(|finding| finding.rule == "MARKDOWN-LINK")
        .collect()
}

/// The four canonical forms the fixture pins, as
/// `(label, destination, target)`.
const CANONICAL_FORMS: &[(&str, &str, &str)] = &[
    (
        "SameDir",
        "./sibling.md",
        "docs/knowledge/alpha/beta/sibling.md",
    ),
    (
        "NestedSibling",
        "./nested/leaf.md",
        "docs/knowledge/alpha/beta/nested/leaf.md",
    ),
    (
        "ParentRelative",
        "../parent.md",
        "docs/knowledge/alpha/parent.md",
    ),
    ("GrandParent", "../../../top.md", "docs/top.md"),
    (
        "Fragment",
        "./sibling.md#heading",
        "docs/knowledge/alpha/beta/sibling.md",
    ),
];

/// The vault-root inputs the writers accept for the same targets — the
/// vocabulary stays vault-root-relative, only emission is relative.
const ROOT_INPUTS: &[(&str, &str)] = &[
    ("SameDir", "docs/knowledge/alpha/beta/sibling.md"),
    ("NestedSibling", "docs/knowledge/alpha/beta/nested/leaf.md"),
    ("ParentRelative", "docs/knowledge/alpha/parent.md"),
    ("GrandParent", "docs/top.md"),
    ("Fragment", "docs/knowledge/alpha/beta/sibling.md#heading"),
];

#[test]
fn link_add_emits_the_canonical_form_for_every_nested_relative_shape() {
    let (vault, source) = nested_vault("emit");
    let ops: Vec<ElementOp> = ROOT_INPUTS
        .iter()
        .map(|(label, uri)| {
            ElementOp::LinkAdd(LinkAddOp {
                label: (*label).to_string(),
                uri: (*uri).to_string(),
                related: None,
                path: vec!["Details".to_string()],
            })
        })
        .collect();
    apply(&vault, SOURCE_REL, &ops);
    let body = fs::read_to_string(&source).unwrap();
    for (label, destination, target) in CANONICAL_FORMS {
        assert!(
            body.contains(&format!("[{label}]({destination})")),
            "the write must persist {destination:?}: {body}"
        );
        assert_resolves_file_relative(SOURCE_REL, destination, target);
    }
    // The vault-root form is accepted as input but never emitted.
    assert!(
        !body.contains("](docs/"),
        "no writer output may carry the vault-root form: {body}"
    );
    assert!(
        lint_findings(&vault, &source).is_empty(),
        "tool-written nested links must lint clean"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_add_emits_the_canonical_form_from_three_levels_down() {
    let (vault, source) = nested_vault("related");
    apply(
        &vault,
        SOURCE_REL,
        &[
            ElementOp::RelatedAdd(RelatedAddOp {
                issue: None,
                doc: Some("docs/knowledge/alpha/beta/nested/leaf.md".to_string()),
                uri: None,
                label: Some("Leaf".to_string()),
            }),
            ElementOp::RelatedAdd(RelatedAddOp {
                issue: None,
                doc: Some("docs/top.md".to_string()),
                uri: None,
                label: Some("Top".to_string()),
            }),
        ],
    );
    let body = fs::read_to_string(&source).unwrap();
    for (label, destination, target) in [
        (
            "Leaf",
            "./nested/leaf.md",
            "docs/knowledge/alpha/beta/nested/leaf.md",
        ),
        ("Top", "../../../top.md", "docs/top.md"),
    ] {
        assert!(
            body.contains(&format!("- [{label}]({destination})")),
            "the Related write must persist {destination:?}: {body}"
        );
        assert_resolves_file_relative(SOURCE_REL, destination, target);
    }
    assert!(
        lint_findings(&vault, &source).is_empty(),
        "tool-written Related links must lint clean"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_writers_accept_the_canonical_form_as_input_too() {
    let (vault, source) = nested_vault("relative-input");
    apply(
        &vault,
        SOURCE_REL,
        &[ElementOp::LinkAdd(LinkAddOp {
            label: "SameDir".to_string(),
            uri: "./sibling.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        })],
    );
    assert!(
        fs::read_to_string(&source)
            .unwrap()
            .contains("[SameDir](./sibling.md)"),
        "the canonical form is a valid input and persists byte-identically"
    );
    assert_eq!(
        lint_findings(&vault, &source),
        [] as [nask_core::lint::Finding; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_bare_stem_form_is_rejected_by_the_writers() {
    let (vault, _source) = nested_vault("stem-rejected");
    let error = try_apply(
        &vault,
        SOURCE_REL,
        &[ElementOp::LinkAdd(LinkAddOp {
            label: "Stem".to_string(),
            uri: "sibling.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        })],
    )
    .expect_err("a bare stem names nothing the writers accept");
    let message = error.to_string();
    assert!(
        message.contains("does not resolve"),
        "the bare-stem rejection must be the locked resolution error: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_stored_vault_root_form_is_reported_with_the_corrected_path() {
    let (vault, source) = nested_vault("stored-root");
    let mut body = fs::read_to_string(&source).unwrap();
    body.push_str("[RootForm](docs/knowledge/alpha/beta/sibling.md)\n");
    fs::write(&source, body).unwrap();
    let findings = markdown_link_findings(&vault, &source);
    assert_eq!(
        findings.len(),
        1,
        "the stored root form must be reported exactly once: {findings:?}"
    );
    let finding = &findings[0];
    assert_eq!(finding.severity, Severity::Error, "{finding:?}");
    assert!(
        finding.message.contains("./sibling.md"),
        "the report must carry the corrected source-relative path: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_stored_stem_form_is_reported_with_the_corrected_path() {
    let (vault, source) = nested_vault("stored-stem");
    let mut body = fs::read_to_string(&source).unwrap();
    // A bare name whose file is not in the source directory: it resolves
    // only by its unique file stem.
    body.push_str("[StemForm](parent.md)\n");
    fs::write(&source, body).unwrap();
    let findings = markdown_link_findings(&vault, &source);
    assert_eq!(
        findings.len(),
        1,
        "the stored stem form must be reported exactly once: {findings:?}"
    );
    let finding = &findings[0];
    assert_eq!(finding.severity, Severity::Error, "{finding:?}");
    assert!(
        finding.message.contains("../parent.md"),
        "the report must carry the corrected source-relative path: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_recorded_canonical_forms_match_the_writer_emitter() {
    // The fixture tables are only meaningful while the production writer
    // formatter emits exactly them; `link_form::emit` is the one
    // formatter every write seam uses, so the check runs through it
    // rather than a test-local normaliser.
    for ((label, destination, target), (_, root_input)) in CANONICAL_FORMS.iter().zip(ROOT_INPUTS) {
        assert_eq!(
            nask_core::link_form::emit(SOURCE_REL, root_input),
            *destination,
            "{label}: the emitter must produce the recorded canonical form"
        );
        assert_resolves_file_relative(SOURCE_REL, destination, target);
        assert!(
            !destination.starts_with("docs/"),
            "{label}: the emitted form is never the vault-root form"
        );
    }
}
