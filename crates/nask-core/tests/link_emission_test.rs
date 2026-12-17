// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Writer emission: the doc link and `## Related` writers persist the
//! canonical source-relative destination — `./name.md` for a
//! same-directory target, the minimal `../` form otherwise — while
//! keeping the vault-root-relative input contract.
//!
//! The rule the emitted form must satisfy is the editor-resolution rule:
//! joining the destination to the source file's directory normalises to
//! the target path, which is what VS Code and GitHub render. The same
//! writes must lint clean under the strict source-relative resolution
//! (no `MARKDOWN-LINK` / `RELTARGET` findings), and removal must match
//! an entry written in either the vault-root or the emitted form.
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

use nask_core::element_ops::{ElementOp, LinkAddOp, LinkEditOp, RelatedAddOp, RelatedRemoveOp};
use nask_core::lint::{
    BlockParserMode, Finding, LintInput, lint_context, lint_file, vault_markdown_rules,
};
use nask_core::unified::{self, UnifiedReadOptions};
use nask_core::vault::Vault;

/// A schema-conformant `doc`-type body carrying the required sections
/// and a `## Related` seed entry (the shape the CLI's `doc create
/// --body-file` path accepts).
fn doc_text(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntype: doc\ntitle: {title}\ncreated: now\nupdated: now\n---\n\n\
         # {title}\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n\
         ## Related\n\n- [seed](https://example.com/seed)\n"
    )
}

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-link-emission-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

/// Write a conformant doc at a vault-relative path, creating parents.
fn write_doc(vault: &Vault, rel_path: &str, id: &str, title: &str) -> PathBuf {
    let path = vault.root.join(rel_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, doc_text(id, title)).unwrap();
    path
}

fn read_version(vault: &Vault, target: &str) -> String {
    unified::read(vault, target, UnifiedReadOptions::default())
        .expect("read")
        .version
        .clone()
}

/// Apply an element-op batch to a target, returning the outcome.
fn apply(vault: &Vault, target: &str, ops: &[ElementOp]) -> unified::ElementEditOutcome {
    let version = read_version(vault, target);
    unified::edit_elements(vault, target, &version, ops, false, false).expect("edit applies")
}

fn body_of(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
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

/// The editor-resolution rule: joining the destination's path part to
/// the source file's directory must normalise to the target path.
fn assert_resolves_file_relative(source_rel: &str, destination: &str, target_rel: &str) {
    let path_part = destination.split('#').next().unwrap_or(destination);
    let joined = Path::new(source_rel).parent().unwrap().join(path_part);
    assert_eq!(
        normalize_lexically(&joined),
        Some(target_rel.to_string()),
        "{destination:?} written from {source_rel:?} must resolve to {target_rel:?}"
    );
}

/// Lint one file through the vault's lint context.
fn lint_findings(vault: &Vault, path: &Path) -> Vec<Finding> {
    let schema = nask_core::schema::builtin_schema();
    let rules = vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) =
        lint_context(vault).expect("lint context");
    let conformance = vault.conformance_config();
    let doc_sections = vault.doc_sections_config().expect("doc sections config");
    let input = LintInput {
        vault,
        placement: nask_core::config::PlacementTable::load(vault),
        register: nask_core::target::RegisterSnapshot::load(vault),
        schema: &schema,
        conformance: &conformance,
        doc_sections: &doc_sections,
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

fn assert_lint_clean(vault: &Vault, path: &Path) {
    let findings = lint_findings(vault, path);
    assert!(
        findings.is_empty(),
        "tool-written links must lint clean, got: {findings:?}"
    );
}

/// The nested source used across the cases: two levels below `docs/`.
const SOURCE_REL: &str = "docs/knowledge/tooling/source.md";

fn seeded_vault(name: &str) -> (Vault, PathBuf) {
    let vault = temp_vault(name);
    let source = write_doc(&vault, SOURCE_REL, "NASK-src001", "Source");
    write_doc(&vault, "docs/peer.md", "NASK-peer01", "Peer");
    write_doc(
        &vault,
        "docs/knowledge/tooling/sibling.md",
        "NASK-sib001",
        "Sibling",
    );
    write_doc(&vault, "docs/knowledge/other.md", "NASK-oth001", "Other");
    (vault, source)
}

#[test]
fn link_add_persists_the_canonical_source_relative_destination() {
    let (vault, source) = seeded_vault("link-add");
    let ops = vec![
        ElementOp::LinkAdd(LinkAddOp {
            label: "Peer".to_string(),
            uri: "docs/peer.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
        ElementOp::LinkAdd(LinkAddOp {
            label: "Sibling".to_string(),
            uri: "docs/knowledge/tooling/sibling.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
        ElementOp::LinkAdd(LinkAddOp {
            label: "Other".to_string(),
            uri: "docs/knowledge/other.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
        ElementOp::LinkAdd(LinkAddOp {
            label: "Fragment".to_string(),
            uri: "docs/peer.md#section".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
    ];
    apply(&vault, SOURCE_REL, &ops);
    let body = body_of(&source);
    for (label, emitted, target) in [
        ("Peer", "../../peer.md", "docs/peer.md"),
        (
            "Sibling",
            "./sibling.md",
            "docs/knowledge/tooling/sibling.md",
        ),
        ("Other", "../other.md", "docs/knowledge/other.md"),
        ("Fragment", "../../peer.md#section", "docs/peer.md"),
    ] {
        assert!(
            body.contains(&format!("[{label}]({emitted})")),
            "the write must persist the canonical form {emitted:?}: {body}"
        );
        assert_resolves_file_relative(SOURCE_REL, emitted, target);
    }
    assert_lint_clean(&vault, &source);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_add_persists_the_canonical_source_relative_destination() {
    let (vault, source) = seeded_vault("related-add");
    let ops = vec![
        ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: Some("docs/peer.md".to_string()),
            uri: None,
            label: Some("Peer".to_string()),
        }),
        ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: Some("docs/knowledge/tooling/sibling.md".to_string()),
            uri: None,
            label: Some("Sibling".to_string()),
        }),
    ];
    apply(&vault, SOURCE_REL, &ops);
    let body = body_of(&source);
    for (label, emitted, target) in [
        ("Peer", "../../peer.md", "docs/peer.md"),
        (
            "Sibling",
            "./sibling.md",
            "docs/knowledge/tooling/sibling.md",
        ),
    ] {
        assert!(
            body.contains(&format!("- [{label}]({emitted})")),
            "the Related write must persist the canonical form {emitted:?}: {body}"
        );
        assert_resolves_file_relative(SOURCE_REL, emitted, target);
    }
    assert_lint_clean(&vault, &source);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn link_add_and_edit_accept_the_canonical_relative_input() {
    let (vault, source) = seeded_vault("relative-input");
    // The canonical form itself is a valid input (no `.` / `..` segment
    // guard may reject it).
    let ops = vec![
        ElementOp::LinkAdd(LinkAddOp {
            label: "Sibling".to_string(),
            uri: "./sibling.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
        ElementOp::LinkAdd(LinkAddOp {
            label: "Other".to_string(),
            uri: "../other.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
        ElementOp::LinkAdd(LinkAddOp {
            label: "Peer".to_string(),
            uri: "../../peer.md".to_string(),
            related: None,
            path: vec!["Details".to_string()],
        }),
    ];
    apply(&vault, SOURCE_REL, &ops);
    let body = body_of(&source);
    for (label, emitted) in [
        ("Sibling", "./sibling.md"),
        ("Other", "../other.md"),
        ("Peer", "../../peer.md"),
    ] {
        assert!(
            body.contains(&format!("[{label}]({emitted})")),
            "relative input must persist byte-identically: {body}"
        );
    }
    // `link_edit` re-emits: a vault-root replacement lands canonical.
    let ops = vec![ElementOp::LinkEdit(LinkEditOp {
        index: 1,
        label: None,
        uri: Some("docs/knowledge/other.md".to_string()),
        path: vec!["Details".to_string()],
    })];
    apply(&vault, SOURCE_REL, &ops);
    let body = body_of(&source);
    assert!(
        body.contains("[Sibling](../other.md)"),
        "link_edit must persist the canonical form: {body}"
    );
    assert!(!body.contains("[Sibling](../other.md)](docs/"), "{body}");
    assert_lint_clean(&vault, &source);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn link_edit_without_label_keeps_a_code_span_label_through_the_element_seam() {
    // The repro through the element-op seam (`doc link edit --uri`
    // desugars here): the label is a code span holding the target path,
    // and a uri-only edit must not blank it.
    let (vault, source) = seeded_vault("code-span-label-edit");
    let text = "---\nid: NASK-src001\ntype: doc\ntitle: Source\ncreated: now\nupdated: now\n---\n\n\
                # Source\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n\
                ## Related\n\n- [`docs/peer.md`](docs/peer.md)\n";
    fs::write(&source, text).unwrap();
    let ops = vec![ElementOp::LinkEdit(LinkEditOp {
        index: 1,
        label: None,
        uri: Some("docs/peer.md".to_string()),
        path: vec!["Related".to_string()],
    })];
    apply(&vault, SOURCE_REL, &ops);
    let body = body_of(&source);
    assert!(
        body.contains("- [`docs/peer.md`](../../peer.md)"),
        "the code-span label must survive a uri-only edit: {body}"
    );
    assert_lint_clean(&vault, &source);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_remove_matches_an_entry_written_in_either_form() {
    let (vault, source) = seeded_vault("related-remove");
    // Written from the vault-root input: the stored form is canonical.
    apply(
        &vault,
        SOURCE_REL,
        &[ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: Some("docs/peer.md".to_string()),
            uri: None,
            label: Some("Peer".to_string()),
        })],
    );
    assert!(
        body_of(&source).contains("- [Peer](../../peer.md)"),
        "precondition: the entry is stored in the emitted form"
    );
    // Remove with the vault-root form: resolution matches the stored
    // relative form.
    let outcome = apply(
        &vault,
        SOURCE_REL,
        &[ElementOp::RelatedRemove(RelatedRemoveOp {
            issue: None,
            doc: Some("docs/peer.md".to_string()),
            uri: None,
        })],
    );
    assert!(outcome.result.changed, "the vault-root form must match");
    assert!(!body_of(&source).contains("[Peer]"), "entry removed");
    // Re-add, then remove with the emitted relative form.
    apply(
        &vault,
        SOURCE_REL,
        &[ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: Some("docs/peer.md".to_string()),
            uri: None,
            label: Some("Peer".to_string()),
        })],
    );
    let outcome = apply(
        &vault,
        SOURCE_REL,
        &[ElementOp::RelatedRemove(RelatedRemoveOp {
            issue: None,
            doc: Some("../../peer.md".to_string()),
            uri: None,
        })],
    );
    assert!(outcome.result.changed, "the emitted form must match");
    assert!(!body_of(&source).contains("[Peer]"), "entry removed");
    assert_lint_clean(&vault, &source);
    fs::remove_dir_all(&vault.root).ok();
}
