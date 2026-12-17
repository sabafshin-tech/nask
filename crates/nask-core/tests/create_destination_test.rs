// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Create-with-a-destination: the entry boundary on both routes, the
//! shared content preflight, canonical destination identity, the
//! ambiguity report, the type conventions and the literal grammar.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::doc::{self, CreatedDoc, DocError};
use nask_core::vault::Vault;
use serde_yaml::Value;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-create-{name}-{}", std::process::id()));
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

/// The known-surface annotations the register patch validates against.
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

fn create_at(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    destination: Option<&str>,
) -> Result<CreatedDoc, DocError> {
    doc::create_doc_with_destination(
        vault,
        doc_type,
        title,
        None,
        None,
        &[],
        destination,
        &gating_annotations(),
    )
}

fn write_tree_file(root: &std::path::Path, relative: &str, body: &str) -> std::path::PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, body).unwrap();
    path
}

fn is_registered_relative(vault: &Vault, relative: &str) -> bool {
    nask_core::target::register_membership(vault, &vault.root.join(relative))
        == nask_core::target::RegisterMembership::Registered
}

// ---------------------------------------------------------------------------
// The entry boundary on both routes.
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_docs_destination_through_a_symlinked_component_is_refused() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("symlink-storage");
    fs::create_dir_all(vault.root.join("docs/templates")).unwrap();
    fs::create_dir_all(vault.root.join("docs/.trash")).unwrap();
    fs::create_dir_all(vault.root.join("docs/guides")).unwrap();
    symlink(
        vault.root.join("docs/templates"),
        vault.root.join("docs/link"),
    )
    .unwrap();

    let error = create_at(&vault, "doc", "Tpl", Some("docs/link/TPL.md"))
        .expect_err("a symlinked component is refused on the docs route");
    assert!(
        error.to_string().contains("symlink"),
        "the refusal names the linked component: {error}"
    );
    assert!(!vault.root.join("docs/templates/TPL.md").exists());

    fs::remove_file(vault.root.join("docs/link")).unwrap();
    symlink(vault.root.join("docs/.trash"), vault.root.join("docs/link")).unwrap();
    let error = create_at(&vault, "doc", "Gone", Some("docs/link/GONE.md"))
        .expect_err("a symlinked trash component is refused on the docs route");
    assert!(error.to_string().contains("symlink"), "{error}");
    assert!(!vault.root.join("docs/.trash/GONE.md").exists());

    fs::remove_file(vault.root.join("docs/link")).unwrap();
    symlink(vault.root.join("docs/guides"), vault.root.join("docs/link")).unwrap();
    let error = create_at(&vault, "doc", "Linked", Some("docs/link/LINKED.md"))
        .expect_err("a symlink alias must not manufacture a second path to one file");
    assert!(error.to_string().contains("symlink"), "{error}");
    assert!(!vault.root.join("docs/guides/LINKED.md").exists());
    assert!(!vault.root.join("docs/link/LINKED.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_docs_destination_with_a_non_directory_ancestor_names_the_clause() {
    let vault = init_vault("docs-ancestor");
    write_tree_file(&vault.root, "docs/guidesfile", "not a directory\n");

    let error = create_at(&vault, "doc", "X", Some("docs/guidesfile/X.md"))
        .expect_err("a file ancestor is refused");

    let message = error.to_string();
    assert!(
        message.contains("ancestor that is not a directory"),
        "the refusal is the boundary clause, never a bare io error: {message}"
    );
    assert!(!message.contains("os error"), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_case_variant_of_an_existing_directory_is_refused() {
    let vault = init_vault("case-alias");
    fs::create_dir_all(vault.root.join("docs/guides")).unwrap();

    let error = create_at(&vault, "doc", "Plan", Some("DOCS/guides/PLAN.md"))
        .expect_err("a case variant of an existing directory is refused");

    assert!(
        error.to_string().contains("only by ASCII case"),
        "the refusal names the existing spelling: {error}"
    );
    assert!(!vault.root.join("DOCS").exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The leaf case alias.
// ---------------------------------------------------------------------------

/// A refusal reads `destination `<path>` <predicate>`: the reason is a
/// clause after the quoted destination, never a noun phrase.
fn assert_refusal_reads_as_a_predicate(message: &str) {
    let rest = message
        .strip_prefix("destination `")
        .unwrap_or_else(|| panic!("the message opens with the quoted destination: {message}"));
    let (path, clause) = rest
        .split_once("` ")
        .unwrap_or_else(|| panic!("the destination is quoted then the clause: {message}"));
    assert!(!path.is_empty(), "{message}");
    let first = clause.split_whitespace().next().unwrap_or_default();
    assert!(
        !matches!(first, "a" | "an" | "the"),
        "the reason must be a predicate after the quoted destination, not a noun phrase: {message}"
    );
    assert!(
        !message.contains("  "),
        "a refusal prints one running line, never a run of spaces: {message:?}"
    );
}

#[test]
fn every_refusal_reads_as_a_predicate() {
    let vault = init_vault("refusal-predicate");
    write_tree_file(&vault.root, "docs/adr/PLAIN.md", "# Plain\n");

    for (doc_type, title, destination) in [
        ("adr", "Plain", "docs/adr/plain-name.md"),
        ("research-note", "R", "R.md"),
        ("doc", "Escape", "../OUT.md"),
        ("doc", "Ancestor", "docs/adr/PLAIN.md/X.md"),
        ("doc", "Spaced", "notes /K.md"),
        ("raw", "Ignored", ".nask/nask.yaml"),
    ] {
        let message = create_at(&vault, doc_type, title, Some(destination))
            .expect_err("each row names a destination the create refuses")
            .to_string();
        assert_refusal_reads_as_a_predicate(&message);
    }

    create_at(&vault, "raw", "Other", Some("OTHER.md")).unwrap();
    let managed = create_at(&vault, "doc", "Other", Some("OTHER.md"))
        .expect_err("a registered destination is refused")
        .to_string();
    assert_refusal_reads_as_a_predicate(&managed);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_leaf_case_variant_is_refused_on_both_routes() {
    let vault = init_vault("leaf-case-alias");

    // Docs route, upper existing: the new leaf resolves to it on a
    // case-insensitive filesystem.
    write_tree_file(
        &vault.root,
        "docs/README.md",
        "---\ntitle: \"Readme\"\ntype: doc\nid: \"NASK-aaaaaa\"\n---\n\n# Readme\n",
    );
    let error = create_at(&vault, "doc", "Readme two", Some("docs/Readme.md"))
        .expect_err("a leaf case variant names no new path");
    assert!(
        error.to_string().contains("only by ASCII case"),
        "the refusal names the existing spelling: {error}"
    );
    assert!(!vault.root.join("docs/Readme.md").exists());

    // Docs route, lower existing: the same rule in the other direction.
    fs::remove_file(vault.root.join("docs/README.md")).unwrap();
    write_tree_file(&vault.root, "docs/Readme.md", "# Lower\n");
    let error = create_at(&vault, "doc", "Upper", Some("docs/README.md"))
        .expect_err("the lower spelling claims the path the upper one holds");
    assert!(error.to_string().contains("only by ASCII case"), "{error}");
    assert!(!vault.root.join("docs/README.md").exists());

    // Register route, lower existing at the vault root.
    write_tree_file(&vault.root, "readme.md", "# lower\n");
    let error = create_at(&vault, "raw", "Upper", Some("README.md"))
        .expect_err("an unregistered leaf case variant is refused on the register route");
    assert!(error.to_string().contains("only by ASCII case"), "{error}");
    assert!(!vault.root.join("README.md").exists());

    // Register route, upper existing: the other direction.
    fs::remove_file(vault.root.join("readme.md")).unwrap();
    write_tree_file(&vault.root, "README.md", "# upper\n");
    let error = create_at(&vault, "raw", "Lower", Some("readme.md"))
        .expect_err("the lower spelling claims the path the upper one holds");
    assert!(error.to_string().contains("only by ASCII case"), "{error}");
    assert!(!vault.root.join("readme.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The shared content preflight.
// ---------------------------------------------------------------------------

#[test]
fn a_body_file_carrying_a_frontmatter_block_is_refused_on_the_register_route() {
    let vault = init_vault("smuggle-body");
    let smuggled = "---\ntitle: \"Smuggled\"\nstatus: \"draft\"\n---\n\n# Body\n";

    let error = doc::create_doc_with_destination(
        &vault,
        "raw",
        "Smuggle",
        Some(smuggled),
        None,
        &[],
        Some("SMUGGLE.md"),
        &gating_annotations(),
    )
    .expect_err("a body beginning with frontmatter is a second identity");

    let message = error.to_string();
    assert!(
        message.contains("frontmatter") && message.contains("`title`"),
        "the refusal names the block's first key and the remedies: {message}"
    );
    assert!(!vault.root.join("SMUGGLE.md").exists());
    assert!(!is_registered_relative(&vault, "SMUGGLE.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_custom_template_whose_body_carries_a_frontmatter_block_is_refused() {
    let vault = init_vault("smuggle-template");
    write_tree_file(
        &vault.root,
        ".nask/templates/docs/raw/raw.md",
        "---\ntitle: \"{{ title }}\"\ntype: raw\n---\n---\nsmuggled: \"yes\"\n---\n\n# {{ title }}\n",
    );

    let error = create_at(&vault, "raw", "Tpl smuggle", Some("TPLSMUG.md"))
        .expect_err("a template body beginning with frontmatter is a second identity");

    assert!(
        error.to_string().contains("`smuggled`"),
        "the refusal names the block's first key: {error}"
    );
    assert!(!vault.root.join("TPLSMUG.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_template_frontmatter_default_renders_into_the_body_on_both_routes() {
    let vault = init_vault("template-context");
    write_tree_file(
        &vault.root,
        ".nask/templates/docs/raw/raw.md",
        "---\ntitle: \"{{ title }}\"\ntype: raw\naudience: community\n---\n# {{ title }}\n\nAudience: {{ audience }}\n",
    );

    let outside = create_at(&vault, "raw", "Outside", Some("OUTSIDE.md")).unwrap();
    assert_eq!(
        fs::read_to_string(&outside.doc.path).unwrap(),
        "# Outside\n\nAudience: community\n",
        "the register route renders the template with the create context"
    );

    let inside = create_at(&vault, "raw", "Inside", Some("docs/inside.md")).unwrap();
    let text = fs::read_to_string(&inside.doc.path).unwrap();
    assert!(
        text.contains("Audience: community"),
        "the frontmatter route renders the same context: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_raw_override_with_a_mandatory_field_is_refused_before_any_write() {
    let vault = init_vault("raw-mandatory");
    append_config(
        &vault,
        "doc_types:\n  raw:\n    fields:\n      owner:\n        kind: mandatory\n",
    );

    let error = create_at(&vault, "raw", "Agent", Some("AGENTS.md"))
        .expect_err("a mandatory field cannot be represented without frontmatter");

    let message = error.to_string();
    assert!(
        message.contains("`owner`") && message.contains("docs tree"),
        "the refusal names the field and both remedies: {message}"
    );
    assert!(!vault.root.join("AGENTS.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_raw_override_with_a_required_section_the_template_lacks_is_refused() {
    let vault = init_vault("raw-section");
    append_config(
        &vault,
        "doc_types:\n  raw:\n    fields: {}\n    sections:\n      - name: \"Ownership\"\n        kind: required\n",
    );

    let error = create_at(&vault, "raw", "Agent", Some("AGENTS.md"))
        .expect_err("a required section no template renders cannot be satisfied in place");

    let message = error.to_string();
    assert!(
        message.contains("`Ownership`")
            && message.contains("the rendered template does not carry them")
            && message.contains("render the section(s) from the type's template"),
        "the template route names the template and its remedy: {message}"
    );
    assert!(!vault.root.join("AGENTS.md").exists());

    // A body override replaces the template, so the diagnosis and the
    // remedy name the body the caller supplied.
    let error = doc::create_doc_with_destination(
        &vault,
        "raw",
        "Agent body",
        Some("# Agent body\n\nNo ownership section here.\n"),
        None,
        &[],
        Some("AGENTBODY.md"),
        &gating_annotations(),
    )
    .expect_err("a body that lacks the section cannot satisfy the manifest in place");
    let message = error.to_string();
    assert!(
        message.contains("the body does not carry them")
            && message.contains("add the section(s) to the body"),
        "the body route names the body and its remedy: {message}"
    );
    assert!(!message.contains("rendered template"), "{message}");
    assert!(!vault.root.join("AGENTBODY.md").exists());

    // The same manifest is satisfiable when the template renders the
    // section: the refusal is about the rendered body, not the manifest.
    write_tree_file(
        &vault.root,
        ".nask/templates/docs/raw/raw.md",
        "---\ntitle: \"{{ title }}\"\ntype: raw\n---\n# {{ title }}\n\n## Ownership\n\nTeam.\n",
    );
    let created = create_at(&vault, "raw", "Agent", Some("AGENTS.md")).unwrap();
    assert_eq!(
        fs::read_to_string(&created.doc.path).unwrap(),
        "# Agent\n\n## Ownership\n\nTeam.\n"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The ambiguity report on both routes.
// ---------------------------------------------------------------------------

#[test]
fn a_docs_tree_create_reports_its_stem_collision() {
    let vault = init_vault("docs-collision");
    create_at(&vault, "doc", "Root agents", Some("docs/AGENTS.md")).unwrap();

    let created = create_at(
        &vault,
        "doc",
        "Guides agents",
        Some("docs/guides/AGENTS.md"),
    )
    .unwrap();

    let collision = created
        .collision
        .expect("a docs-tree create reports the ambiguity it creates");
    assert_eq!(collision.stem, "AGENTS");
    assert_eq!(collision.bare_spelling, doc::BareSpelling::Ambiguous);
    let docs: Vec<&str> = collision
        .candidates
        .iter()
        .filter(|candidate| candidate.class == doc::StemCandidateClass::DocsTreeDoc)
        .map(|candidate| candidate.reference.as_str())
        .collect();
    assert!(docs.contains(&"docs/AGENTS.md"), "{docs:?}");
    assert!(docs.contains(&"docs/guides/AGENTS.md"), "{docs:?}");
    assert_eq!(created.key, "docs/guides/AGENTS.md");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_docs_create_beside_a_same_stem_register_key_reports_both_classes() {
    let vault = init_vault("docs-register-collision");
    create_at(&vault, "raw", "Agent guide", Some("AGENTS.md")).unwrap();

    let created = create_at(&vault, "doc", "Docs agents", Some("docs/AGENTS.md")).unwrap();

    let collision = created.collision.expect("the register key is a candidate");
    assert!(
        collision.candidates.iter().any(|candidate| {
            candidate.class == doc::StemCandidateClass::RegisterKey
                && candidate.reference == "AGENTS.md"
                && candidate.escape == "./AGENTS.md"
        }),
        "{collision:?}"
    );
    assert!(
        collision.candidates.iter().any(|candidate| {
            candidate.class == doc::StemCandidateClass::DocsTreeDoc
                && candidate.reference == "docs/AGENTS.md"
        }),
        "{collision:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_docs_create_reports_the_issue_id_and_frontmatter_id_classes() {
    let vault = init_vault("docs-id-collision");
    let issue = nask_core::issue::create_issue(&vault, "Shadow", Some("body")).unwrap();

    let live = create_at(
        &vault,
        "doc",
        "Issue shadow",
        Some(&format!("docs/{}.md", issue.id)),
    )
    .unwrap();
    let live_collision = live.collision.expect("the live id is a candidate");
    assert_eq!(
        live_collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(issue.id)
    );
    assert!(
        live_collision
            .candidates
            .iter()
            .any(|candidate| candidate.class == doc::StemCandidateClass::LiveIssue),
        "{live_collision:?}"
    );

    let first = create_at(&vault, "doc", "Carrier", None).unwrap();
    let first_id = first.doc.field_str("id").expect("minted id");
    let by_id = create_at(
        &vault,
        "doc",
        "Named after id",
        Some(&format!("docs/{first_id}.md")),
    )
    .unwrap();
    let id_collision = by_id.collision.expect("the frontmatter id is a candidate");
    assert!(
        id_collision
            .candidates
            .iter()
            .any(|candidate| candidate.class == doc::StemCandidateClass::DocFrontmatterId),
        "{id_collision:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// ADR identity and convention-bound types.
// ---------------------------------------------------------------------------

#[test]
fn an_adr_file_name_without_a_slug_carries_its_number() {
    let vault = init_vault("adr-bare-number");
    create_at(&vault, "adr", "First", None).unwrap();

    let named = create_at(&vault, "adr", "Named bare", Some("docs/adr/ADR-0042.md")).unwrap();
    let frontmatter = named.doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(
        frontmatter.get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0042".to_string())),
        "the name's number is the document's number"
    );

    let next = create_at(&vault, "adr", "Next derived", None).unwrap();
    assert_eq!(
        next.doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0043".to_string())),
        "the sequence accounts for the named number"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_destination_outside_the_adr_directory_carries_its_number() {
    let vault = init_vault("adr-outside");
    fs::create_dir_all(vault.root.join("docs/guides")).unwrap();

    let named = create_at(
        &vault,
        "adr",
        "Guides adr",
        Some("docs/guides/ADR-0002-g.md"),
    )
    .expect("a named destination outside the ADR directory is allowed");
    assert_eq!(
        named
            .doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0002".to_string())),
        "the name's number is the document's number"
    );

    let next = create_at(&vault, "adr", "Next derived", None).unwrap();
    assert_eq!(
        next.doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0003".to_string())),
        "the sequence sees an ADR outside the ADR directory, so the number is never reused"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_below_a_subdirectory_of_the_adr_directory_is_allowed() {
    let vault = init_vault("adr-subdirectory");

    let created = create_at(&vault, "adr", "Nested", Some("docs/adr/sub/ADR-0050-x.md"))
        .expect("a nested destination is a placement question, not a refusal");
    assert_eq!(
        created
            .doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0050".to_string()))
    );

    let next = create_at(&vault, "adr", "After nested", None).unwrap();
    assert_eq!(
        next.doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0051".to_string())),
        "a nested ADR claims its number"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_directory_destination_derives_a_numbered_file() {
    let vault = init_vault("adr-directory-leg");

    let created = create_at(&vault, "adr", "Via dir", Some("docs/adr/")).unwrap();

    assert_eq!(
        created.doc.path,
        vault.root.join("docs/adr/ADR-0001-via-dir.md"),
        "the directory leg derives the numbered name"
    );
    assert_eq!(
        created
            .doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0001".to_string()))
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_file_name_without_a_number_is_refused() {
    let vault = init_vault("adr-unnumbered");

    let error = create_at(&vault, "adr", "Plain", Some("docs/adr/plain-name.md"))
        .expect_err("a name that spells no number cannot carry an ADR identity");

    assert_eq!(
        error.to_string(),
        "destination `docs/adr/plain-name.md` carries no ADR number in its file name: name it \
         `ADR-NNNN-<slug>.md`, or name a directory destination and the number is derived",
        "the reason is a predicate after the quoted destination"
    );
    assert!(!vault.root.join("docs/adr/plain-name.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_duplicate_adr_number_written_in_frontmatter_is_refused() {
    let vault = init_vault("adr-duplicate-frontmatter");
    write_tree_file(
        &vault.root,
        "docs/adr/legacy.md",
        "---\ntitle: \"Legacy\"\ntype: adr\nadr: \"ADR-0001\"\n---\n\n# Legacy\n",
    );

    let error = create_at(&vault, "adr", "Second", Some("docs/adr/ADR-0001-second.md"))
        .expect_err("the number is already claimed");

    assert!(
        matches!(error, DocError::Exists(_)),
        "the existing ADR is the refusal: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_research_note_root_destination_is_refused_and_a_segment_sets_the_category() {
    let vault = init_vault("research-category");
    fs::create_dir_all(vault.root.join("docs/research")).unwrap();

    let error = create_at(&vault, "research-note", "Root note", Some("docs/research/"))
        .expect_err("the research root names no category");
    assert!(
        error.to_string().contains("category"),
        "the refusal names the category contract: {error}"
    );
    assert!(!vault.root.join("docs/research/root-note.md").exists());

    let created = create_at(
        &vault,
        "research-note",
        "Finding",
        Some("docs/research/tooling/finding.md"),
    )
    .unwrap();
    assert_eq!(
        created
            .doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("category".to_string())),
        Some(&Value::String("tooling".to_string())),
        "the category is the directory"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_research_note_category_that_disagrees_with_the_destination_is_refused() {
    let vault = init_vault("research-mismatch");

    let error = doc::create_doc_with_destination(
        &vault,
        "research-note",
        "Finding",
        None,
        Some("alpha"),
        &[],
        Some("docs/research/tooling/finding.md"),
        &gating_annotations(),
    )
    .expect_err("the flag and the destination name different categories");

    assert!(
        error.to_string().contains("tooling") && error.to_string().contains("alpha"),
        "the refusal names both spellings: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The literal grammar.
// ---------------------------------------------------------------------------

#[test]
fn the_grammar_reads_the_callers_literal_value() {
    let vault = init_vault("literal-grammar");

    for (input, needle) in [
        (" SPACED.md ", "names neither a file nor a directory"),
        ("notes/K.md ", "names neither a file nor a directory"),
        ("C:relative.md", "drive prefix"),
        ("notes\\K.md", "backslash"),
        ("notes/\u{0}K.md", "control"),
        ("notes/K\u{7}.md", "control"),
        ("notes./K.md", "trailing dot"),
        ("notes /K.md", "space"),
    ] {
        let error = create_at(&vault, "raw", "K", Some(input))
            .expect_err("the literal grammar refuses the value");
        assert!(
            error.to_string().contains(needle),
            "{input:?} must be refused ({needle}): {error}"
        );
    }
    assert!(!vault.root.join("SPACED.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_dot_slash_destination_names_the_vault_root() {
    let vault = init_vault("dot-slash-root");

    let created = create_at(&vault, "raw", "Here", Some("./")).unwrap();

    assert_eq!(created.doc.path, vault.root.join("here.md"));
    assert_eq!(created.key, "here.md");
    assert_eq!(fs::read_to_string(&created.doc.path).unwrap(), "# Here\n");
    assert!(is_registered_relative(&vault, "here.md"));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The ADR title guard and the docs tree's hidden rule.
// ---------------------------------------------------------------------------

#[test]
fn an_adr_may_share_a_title_with_an_ordinary_document() {
    let vault = init_vault("adr-title-shared-doc");

    let document = create_at(&vault, "doc", "Plan", None).unwrap();
    assert_eq!(document.key, "docs/knowledge/plan.md");

    let adr =
        create_at(&vault, "adr", "Plan", None).expect("the duplicate-title rule is ADR-specific");
    assert_eq!(
        adr.doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0001".to_string())),
        "an ordinary document claims no ADR number"
    );

    // The reverse order is allowed as well: an ADR title does not reserve
    // the title for another type.
    let document = create_at(&vault, "doc", "Another", None).unwrap();
    assert_eq!(document.key, "docs/knowledge/another.md");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn two_adrs_with_one_title_still_collide_in_both_orders() {
    let vault = init_vault("adr-title-duplicate");

    create_at(&vault, "adr", "Shared decision", None).unwrap();
    let error = create_at(&vault, "adr", "Shared decision", None)
        .expect_err("a second ADR with one title is the same decision");
    assert!(
        matches!(error, DocError::Exists(_)),
        "the existing ADR is the refusal: {error}"
    );

    // The named-file order: the number is free but the title is taken.
    let error = create_at(
        &vault,
        "adr",
        "Shared decision",
        Some("docs/adr/ADR-0009-x.md"),
    )
    .expect_err("a named destination does not lift the title rule");
    assert!(matches!(error, DocError::Exists(_)), "{error}");
    assert!(!vault.root.join("docs/adr/ADR-0009-x.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_document_may_be_created_after_an_adr_with_its_title() {
    let vault = init_vault("adr-title-doc-after");

    create_at(&vault, "adr", "Decision", None).unwrap();
    let document = create_at(&vault, "doc", "Decision", None)
        .expect("an ADR's title reserves nothing for another type");
    assert_eq!(document.key, "docs/knowledge/decision.md");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_hidden_component_is_refused_inside_the_docs_tree() {
    let vault = init_vault("docs-hidden");

    let error = create_at(&vault, "doc", "Draft", Some("docs/.draft.md"))
        .expect_err("the content walk never lists a dot-name");
    let message = error.to_string();
    assert!(
        message.contains("hidden component") && message.contains("never lists"),
        "the refusal names the rule and the consequence: {message}"
    );
    assert!(
        message.contains("register") || message.contains("visible path"),
        "the refusal offers a remedy: {message}"
    );
    assert!(!vault.root.join("docs/.draft.md").exists());

    let error = create_at(&vault, "doc", "Hidden", Some("docs/.hidden/X.md"))
        .expect_err("a hidden directory component is refused");
    assert!(error.to_string().contains("hidden component"), "{error}");
    assert!(!vault.root.join("docs/.hidden/X.md").exists());

    let error = create_at(&vault, "doc", "Hidden dir", Some("docs/.draft/"))
        .expect_err("a hidden directory destination is refused");
    assert!(error.to_string().contains("hidden component"), "{error}");
    assert!(!vault.root.join("docs/.draft").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_hidden_adr_directory_is_refused_and_leaves_no_number_hole() {
    let vault = init_vault("adr-hidden");

    let error = create_at(
        &vault,
        "adr",
        "Hidden",
        Some("docs/.decisions/ADR-0005-h.md"),
    )
    .expect_err("a hidden ADR directory would sit outside the content walk");
    assert!(error.to_string().contains("hidden component"), "{error}");
    assert!(!vault.root.join("docs/.decisions/ADR-0005-h.md").exists());

    let derived = create_at(&vault, "adr", "Visible", None).unwrap();
    assert_eq!(
        derived
            .doc
            .doc
            .frontmatter
            .as_ref()
            .unwrap()
            .get(Value::String("adr".to_string())),
        Some(&Value::String("ADR-0001".to_string())),
        "no hidden ADR ever claims a number"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_hidden_path_outside_the_docs_tree_still_registers() {
    let vault = init_vault("register-hidden");

    let created = create_at(
        &vault,
        "raw",
        "Pull request",
        Some(".github/PULL_REQUEST_TEMPLATE.md"),
    )
    .expect("the register route's hidden-path allowance is a different rule");
    assert_eq!(created.key, ".github/PULL_REQUEST_TEMPLATE.md");
    assert!(is_registered_relative(
        &vault,
        ".github/PULL_REQUEST_TEMPLATE.md"
    ));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Refusal order and ignored parameters.
// ---------------------------------------------------------------------------

#[test]
fn already_managed_is_reported_before_the_manifest_preflight() {
    let vault = init_vault("order-managed");
    let created = create_at(&vault, "raw", "Other", Some("OTHER.md")).unwrap();
    assert_eq!(created.key, "OTHER.md");

    let error = create_at(&vault, "research-note", "Other", Some("OTHER.md"))
        .expect_err("a registered destination is refused");
    assert!(
        error.to_string().contains("already managed"),
        "already managed outranks the manifest preflight: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_manifest_preflight_refuses_unrepresentable_fields_with_both_remedies() {
    let vault = init_vault("order-admission");

    // A built-in witness: research-note's mandatory `category` lies
    // outside `{type, title}` and is refused before anything is written.
    let error = create_at(&vault, "research-note", "R", Some("R.md"))
        .expect_err("a mandatory field outside {type, title} is refused");
    let message = error.to_string();
    assert!(message.contains("`category`"), "{message}");
    assert!(
        message.contains("create the document in the docs tree"),
        "the first remedy is named: {message}"
    );
    assert!(
        message.contains("choose a type without that field"),
        "the second remedy is named: {message}"
    );
    assert!(!vault.root.join("R.md").exists());
    assert!(
        !config_text(&vault).contains("R.md"),
        "no register entry was written"
    );

    // A second built-in witness: adr's mandatory `status`.
    let error = create_at(&vault, "adr", "Decision", Some("DECISION.md"))
        .expect_err("adr's mandatory status is unrepresentable in place");
    assert!(error.to_string().contains("`status`"), "{error}");
    assert!(!vault.root.join("DECISION.md").exists());

    // A custom mandatory field is refused the same way.
    append_config(
        &vault,
        "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n      \
         owner:\n        kind: mandatory\n",
    );
    let error = create_at(&vault, "article", "Note", Some("ARTICLE.md"))
        .expect_err("a mandatory custom field is refused");
    let message = error.to_string();
    assert!(message.contains("`owner`"), "{message}");
    assert!(message.contains("docs tree"), "{message}");
    assert!(
        message.contains("choose a type without that field"),
        "{message}"
    );
    assert!(!vault.root.join("ARTICLE.md").exists());
    assert!(
        !config_text(&vault).contains("ARTICLE.md"),
        "no register entry was written"
    );
    fs::remove_dir_all(&vault.root).ok();

    // A registered destination still outranks the manifest preflight.
    let vault = init_vault("order-admission-managed");
    create_at(&vault, "raw", "Other", Some("OTHER.md")).unwrap();
    let error = create_at(&vault, "research-note", "R", Some("OTHER.md"))
        .expect_err("a registered destination is refused first");
    assert!(
        error.to_string().contains("already managed"),
        "already managed outranks the manifest preflight: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn creating_a_readme_at_the_root_registers_it_and_validates_clean() {
    let vault = init_vault("create-readme");
    let created = create_at(&vault, "readme", "nask", Some("README.md"))
        .expect("the generalised readme type is creatable in place");
    assert_eq!(created.declared_type.as_deref(), Some("readme"));
    assert_eq!(created.key, "README.md");
    assert!(is_registered_relative(&vault, "README.md"));
    let body = fs::read_to_string(&created.doc.path).unwrap();
    assert!(
        !body.starts_with("---"),
        "a registered create writes no frontmatter: {body}"
    );
    assert!(body.contains("## What nask is"), "{body}");

    let paths = [vault.root.join("README.md")];
    let run = nask_core::validate::validate_run(
        &vault,
        &nask_core::validate::ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .unwrap();
    assert!(run.violations.is_empty(), "{:?}", run.violations);
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the created README");
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the rendered template satisfies the seven-section default: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn every_builtin_type_with_a_template_and_representable_fields_creates_in_place() {
    let vault = init_vault("create-builtin-register-gate");
    let schema = nask_core::schema::builtin_schema();
    let mut checked = 0;
    for name in nask_core::template::builtin_doc_template_names() {
        if !schema.doc_types.contains_key(name) || name == "adr" || name == "research-note" {
            continue;
        }
        let path = format!("GEN-{name}.md");
        let created = create_at(&vault, name, "Sample title", Some(&path))
            .unwrap_or_else(|error| panic!("{name} at {path}: {error}"));
        assert_eq!(created.declared_type.as_deref(), Some(name));
        let body = fs::read_to_string(&created.doc.path).unwrap();
        assert!(
            !body.starts_with("---"),
            "{name}: a registered create writes no frontmatter"
        );
        let paths = [vault.root.join(&path)];
        let run = nask_core::validate::validate_run(
            &vault,
            &nask_core::validate::ValidateOptions {
                paths: &paths,
                findings_only: false,
            },
        )
        .unwrap_or_else(|error| panic!("{name}: validate: {error}"));
        assert!(run.violations.is_empty(), "{name}: {:?}", run.violations);
        let report = run
            .findings
            .iter()
            .find(|report| report.path == path)
            .unwrap_or_else(|| panic!("{name}: report"));
        assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.rule != "SECTIONS"),
            "{name}: {:?}",
            report.findings
        );
        checked += 1;
    }
    assert!(
        checked >= 20,
        "expected the built-in template family, checked {checked}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_category_is_refused_on_the_register_route() {
    let vault = init_vault("category-register");

    let error = doc::create_doc_with_destination(
        &vault,
        "raw",
        "Cat",
        None,
        Some("alpha"),
        &[],
        Some("CAT.md"),
        &gating_annotations(),
    )
    .expect_err("a registered file has no frontmatter for a category");

    assert!(
        error.to_string().contains("frontmatter"),
        "the refusal gives the same reason as a field: {error}"
    );
    assert!(!vault.root.join("CAT.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Derived placement: a blocked placement directory names the path and type
// ---------------------------------------------------------------------------

#[test]
fn a_file_at_the_placement_directory_is_the_ancestor_refusal() {
    let vault = init_vault("placement-base-file");
    write_tree_file(&vault.root, "docs/reference", "not a directory\n");
    append_config(&vault, "doc_types:\n  doc:\n    dir: reference\n");

    let error = create_at(&vault, "doc", "Blocked", None)
        .expect_err("a file at the placement directory blocks the create");

    let message = error.to_string();
    assert!(
        message.contains("ancestor that is not a directory"),
        "the refusal is the ancestor clause: {message}"
    );
    assert!(
        message.contains("docs/reference"),
        "the refusal names the path: {message}"
    );
    assert!(
        !message.starts_with("io error"),
        "the refusal is the path clause, never a bare io error: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_refused_declaration_blocks_a_derived_create_but_not_a_named_destination() {
    let vault = init_vault("placement-refusal-create");
    append_config(
        &vault,
        "doc_types:\n  research-note:\n    dir: notes\n  changelog:\n    dir: knowledge\n",
    );

    let error = create_at(&vault, "research-note", "Refused Note", None)
        .expect_err("a research-note may not declare a base other than research");
    assert!(
        error.to_string().contains("must be `research`"),
        "the refusal names the rule: {error}"
    );
    assert!(
        !vault.root.join("docs/notes").exists(),
        "nothing is created at the refused base"
    );

    let error = create_at(&vault, "changelog", "Refused Changelog", None)
        .expect_err("a register type may not declare a placement");
    assert!(
        error.to_string().contains("must not be declared"),
        "the refusal names the register rule: {error}"
    );

    // An explicit destination does not resolve placement, so the same
    // declarations do not block it.
    let named = create_at(
        &vault,
        "research-note",
        "Named Note",
        Some("docs/research/tooling/named.md"),
    )
    .expect("a named destination is not a placement resolution");
    assert_eq!(named.key, "docs/research/tooling/named.md");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_non_portable_declaration_blocks_the_derived_create() {
    let vault = init_vault("placement-non-portable-create");
    append_config(&vault, "doc_types:\n  doc:\n    dir: C:foo\n");

    let error = create_at(&vault, "doc", "Windows Escape", None)
        .expect_err("a drive-relative base is not portable");
    assert!(
        error.to_string().contains("doc_types.doc.dir"),
        "the refusal names the key: {error}"
    );
    assert!(
        !vault.root.join("docs").join("C:foo").exists(),
        "nothing is created outside the docs root"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The declared register-type hole: the config domain must refuse the key,
/// the create must never build the retired directory, and the legal
/// `docs/<FILE>.md` location must stay legal (no PLACEMENT finding).
#[test]
fn a_register_type_placement_declaration_is_refused_at_check_and_at_use() {
    let vault = init_vault("register-placement-hole");
    append_config(
        &vault,
        "doc_types:\n  contributing-guide:\n    dir: community\n",
    );

    let findings =
        nask_core::config::validate_text(&vault, &config_text(&vault), &gating_annotations());
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("doc_types.contributing-guide.dir")),
        "the checker is loud: {findings:?}"
    );

    let error = create_at(&vault, "contributing-guide", "CONTRIBUTING", None)
        .expect_err("a register type claims no placement");
    assert!(
        error.to_string().contains("must not be declared"),
        "the create refuses in user terms: {error}"
    );
    assert!(
        !vault.root.join("docs/community").exists(),
        "the retired directory is never built"
    );

    // The use-side rule: the table does not honour the declaration, so the
    // legal docs/ location carries no PLACEMENT finding.
    let placement = nask_core::config::PlacementTable::load(&vault);
    assert_eq!(placement.dir("contributing-guide"), None);
    assert!(placement.refusal("contributing-guide").is_some());

    // PLACEMENT answers from the same lookup and returns before any
    // finding when the type has no base, so an empty `dir` is exactly the
    // no-finding state for the legal `docs/CONTRIBUTING.md` location.
    write_tree_file(
        &vault.root,
        "docs/CONTRIBUTING.md",
        "---\ntype: contributing-guide\ntitle: Contributing\n---\n\n# Contributing\n",
    );
    assert!(
        placement.dir("contributing-guide").is_none(),
        "a legal docs/ location carries no placement finding"
    );
    fs::remove_dir_all(&vault.root).ok();
}
