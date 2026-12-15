// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc format / version-token / trailing-newline / placeholders tests.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::doc::{self, DocError};
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-doc-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    let vault = Vault::init(&dir, "NASK").unwrap();
    nask_core::test_support::set_vault_author(&dir, "doc-format-tester")
        .expect("pin the scratch vault author");
    vault
}

/// Overwrite `.nask/nask.yaml` with a minimal `version`/`prefix`/`status_fsm`
/// header plus the given override block (`doc_sections` toggles etc.).
fn write_doc_sections_config(vault: &Vault, block: &str) {
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\n{block}\n",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
}

// ---------------------------------------------------------------------------

/// Compute the sha256 version token of a file's current bytes (parity
/// with the CLI/MCP `read` tool's `version` field).
fn file_version(path: &std::path::Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    nask_core::edit_batch::version_for(&text)
}

#[test]
fn import_overwrite_rejects_missing_version_for_existing_nask_doc() {
    // An existing nask doc with auto-field drift (missing `created`) goes
    // through the overwrite path; the missing-version caller is rejected
    // before any byte on disk is touched.
    let vault = init_vault("import-overwrite-missing-version");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Drifty",
        Some("# Drifty\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    // Strip the `created` auto field so the cheap
    // frontmatter_field_problem check reports it as a problem — the
    // import then takes the convert path. The `type` field stays so
    // the file is still recognized as an existing nask doc for caller
    // version purposes.
    let on_disk = fs::read_to_string(&doc.path).unwrap();
    let stripped = nask_core::parse::remove_frontmatter_key(&on_disk, "created").unwrap();
    fs::write(&doc.path, &stripped).unwrap();
    let before_version = file_version(&doc.path);

    let err = doc::import_doc_opts_with_schema_checked(
        &vault,
        &doc.path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: false,
        },
        "",
    )
    .expect_err("missing version must fail");
    let message = err.to_string();
    assert!(
        message.contains("version"),
        "missing-version error must mention version: {message}"
    );
    assert!(
        message.contains("required") || message.contains("missing"),
        "missing-version error must be loud: {message}"
    );
    assert_eq!(file_version(&doc.path), before_version);
    assert!(!fs::read_to_string(&doc.path).unwrap().contains("created:"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_overwrite_rejects_stale_version_before_write() {
    // An external mutation makes the caller-supplied version stale; the
    // stale token must fail before any byte on disk is touched (the same
    // preflight pattern as write_doc_body_checked).
    let vault = init_vault("import-overwrite-stale-version");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Stale drifty",
        Some("# Stale drifty\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    // Strip the `created` auto field so the convert path is taken.
    let on_disk = fs::read_to_string(&doc.path).unwrap();
    let stripped = nask_core::parse::remove_frontmatter_key(&on_disk, "created").unwrap();
    fs::write(&doc.path, &stripped).unwrap();
    let pre_version = file_version(&doc.path);

    // External edit while the caller holds the pre-version token.
    let external = fs::read_to_string(&doc.path)
        .unwrap()
        .replace("body", "external edit");
    fs::write(&doc.path, &external).unwrap();

    let err = doc::import_doc_opts_with_schema_checked(
        &vault,
        &doc.path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: false,
        },
        &pre_version,
    )
    .expect_err("stale version must fail");
    let message = err.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    assert_eq!(fs::read_to_string(&doc.path).unwrap(), external);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_overwrite_with_fresh_version_advances_token() {
    // A fresh caller version on the overwrite path writes the missing
    // frontmatter keys, advances the version token, and persists the file.
    //
    // To force the convert path on an existing nask doc we strip the
    // `type` field from the frontmatter (the cheap
    // `frontmatter_field_problem` check reports it as a problem, so
    // the canonical import goes through the convert path).
    let vault = init_vault("import-overwrite-fresh-version");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Fresh drifty",
        Some("# Fresh drifty\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    // Strip the `created` auto field so the doc fails the cheap
    // frontmatter_field_problem check — the import then takes the
    // convert path and writes `created` back.
    let on_disk = fs::read_to_string(&doc.path).unwrap();
    let stripped = nask_core::parse::remove_frontmatter_key(&on_disk, "created").unwrap();
    fs::write(&doc.path, &stripped).unwrap();
    let pre_version = file_version(&doc.path);

    // No-op detection does not hold: the doc is missing the `type` field,
    // so import must run the convert path.
    let outcome = doc::import_doc_opts_with_schema_checked(
        &vault,
        &doc.path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: false,
        },
        &pre_version,
    )
    .expect("fresh version must write");
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "overwrite path must convert: {outcome:?}"
    );

    let on_disk_after = fs::read_to_string(&doc.path).unwrap();
    assert!(
        on_disk_after.contains("created:"),
        "frontmatter must now carry created: {on_disk_after}"
    );
    let after_version = file_version(&doc.path);
    assert_ne!(after_version, pre_version, "version must advance");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_fresh_conversion_needs_no_caller_version() {
    // A foreign markdown file (no frontmatter) being converted into a nask
    // doc needs no caller version: the freshly generated artifact IS the
    // version.
    let vault = init_vault("import-fresh-no-version");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("legacy.md");
    fs::write(&path, "# Legacy\n\nBody.\n").unwrap();

    // Empty caller token must succeed on the fresh-conversion path —
    // no existing nask doc to overwrite, the artifact IS the version.
    let outcome = doc::import_doc_opts_with_schema_checked(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: false,
        },
        "",
    )
    .expect("fresh conversion needs no caller version");
    assert!(matches!(outcome, doc::ImportOutcome::Converted { .. }));
    let on_disk = fs::read_to_string(vault.docs_dir().join("knowledge/legacy.md")).unwrap();
    for required in ["id:", "type:", "title:", "created:", "updated:"] {
        assert!(
            on_disk.contains(required),
            "frontmatter must carry {required}: {on_disk}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_rejects_missing_version() {
    // A missing caller token fails before any rename or rewrite.
    let vault = init_vault("rename-missing-version");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Renamable",
        Some("# Renamable\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let original_path = doc.path.clone();

    let err = doc::doc_rename_checked(&vault, &doc.path.display().to_string(), "renamed", "")
        .expect_err("missing version must fail");
    let message = err.to_string();
    assert!(
        message.contains("version"),
        "missing-version error must mention version: {message}"
    );
    assert!(
        message.contains("required") || message.contains("missing"),
        "missing-version error must be loud: {message}"
    );
    assert!(
        original_path.is_file(),
        "missing-version must NOT rename the file: {}",
        original_path.display()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_rejects_stale_version_before_rename() {
    // A stale caller version fails before the rename or any inbound-link
    // rewrite happens; the on-disk file at the original path is unchanged.
    let vault = init_vault("rename-stale-version");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Stale renamable",
        Some("# Stale renamable\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_version = file_version(&doc.path);

    // External mutation invalidates the pre-version token.
    let external = fs::read_to_string(&doc.path)
        .unwrap()
        .replace("body", "external edit");
    fs::write(&doc.path, &external).unwrap();

    let original_path = doc.path.clone();
    let err = doc::doc_rename_checked(
        &vault,
        &doc.path.display().to_string(),
        "renamed",
        &pre_version,
    )
    .expect_err("stale version must fail");
    let message = err.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    assert!(
        original_path.is_file(),
        "stale-version must NOT rename: {}",
        original_path.display()
    );
    let on_disk = fs::read_to_string(&original_path).unwrap();
    assert!(
        on_disk.contains("external edit"),
        "original path must still carry the external edit content (no rename happened): {on_disk}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_with_no_inbound_links_succeeds() {
    // A doc with no inbound links renames to the new stem; the new path
    // carries the doc and the old path is gone.
    let vault = init_vault("rename-no-inbound");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Lonely",
        Some("# Lonely\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_version = file_version(&doc.path);
    let original_path = doc.path.clone();

    let new_path = doc::doc_rename_checked(
        &vault,
        &doc.path.display().to_string(),
        "new-lonely",
        &pre_version,
    )
    .expect("rename must succeed");
    assert_eq!(new_path, vault.docs_dir().join("knowledge/new-lonely.md"));
    assert!(new_path.is_file(), "new path must hold the renamed doc");
    assert!(
        !original_path.is_file(),
        "old path must be gone after rename"
    );
    // The version is the sha256 of the file bytes; rename does not
    // touch the body, so the version stays the same — the rename is
    // content-neutral. Subsequent reads return the unchanged token.
    let after_version = file_version(&new_path);
    assert_eq!(
        after_version, pre_version,
        "rename does not change bytes; version stays the same"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_rewrites_every_inbound_wikilink_atomically() {
    // Every inbound wikilink to the renamed doc is rewritten to the new
    // stem; after the rename, the rewritten links still resolve to the
    // moved file. The rename is atomic: either every inbound file is
    // rewritten or none.
    let vault = init_vault("rename-inbound-rewrites");
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let anchor_pre_version = file_version(&anchor.path);

    // Three inbound docs each carry one wikilink to the anchor (stem
    // form: `[[anchor]]`).
    let mut backlink_pre_versions = Vec::new();
    for title in ["Source A", "Source B", "Source C"] {
        let body = format!("# {title}\n\nlinks to [[anchor]]\n");
        let src = doc::create_doc_with(&vault, "doc", title, Some(&body), None::<&str>).unwrap();
        backlink_pre_versions.push((src.path.clone(), file_version(&src.path)));
    }

    let new_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "renamed-anchor",
        &anchor_pre_version,
    )
    .expect("rename must succeed");

    // The anchor moved.
    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/renamed-anchor.md")
    );
    assert!(new_path.is_file());
    assert!(!anchor.path.is_file());

    // Every inbound link now points to the new stem and still resolves.
    for (src_path, _) in &backlink_pre_versions {
        let text = fs::read_to_string(src_path).unwrap();
        assert!(
            text.contains("[[renamed-anchor]]"),
            "inbound link must rewrite to the new stem: {text}"
        );
        assert!(
            !text.contains("[[anchor]]"),
            "old stem must be gone from inbound: {text}"
        );
    }
    let graph = nask_core::graph::build_vault_graph(&vault).expect("graph");
    for (src_path, _) in &backlink_pre_versions {
        // Build a vault-relative path with `/` separators (the graph
        // stores paths in this form).
        let relative = src_path
            .strip_prefix(&vault.root)
            .unwrap_or(src_path)
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let forward = graph.forward_links(&relative);
        assert!(
            forward
                .iter()
                .any(|target| target.contains("renamed-anchor")),
            "rewritten inbound link must still resolve from {relative}: {forward:?}"
        );
    }
    // The renamed file's own forward links (none in this test) are
    // untouched and dangling-list is empty.
    assert_eq!(
        graph.dangling_links("docs/knowledge/renamed-anchor.md"),
        [] as [std::string::String; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_binds_to_exact_path_under_duplicate_stems() {
    // Two docs with the same stem resolve the rename to the exact path the
    // caller named. The unrelated sibling stays untouched (no false rename
    // binding), and every inbound link pointing to the original doc is
    // rewritten to the new exact path.
    let vault = init_vault("rename-duplicate-stem");
    let primary = doc::create_doc_with(
        &vault,
        "doc",
        "Primary",
        Some("# Primary\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    // Add a sibling with the same stem but a different parent dir.
    let sibling_dir = vault.docs_dir().join("other");
    fs::create_dir_all(&sibling_dir).unwrap();
    let sibling_path = sibling_dir.join("primary.md");
    fs::write(
        &sibling_path,
        "---\nid: NASK-zzzzzz\ntitle: Sibling\ntype: doc\ncreated: 2026-08-01T00:00:00Z\nupdated: 2026-08-01T00:00:00Z\n---\n\n# Sibling\n\nbody\n",
    )
    .unwrap();
    let primary_pre_version = file_version(&primary.path);

    let new_path = doc::doc_rename_checked(
        &vault,
        &primary.path.display().to_string(),
        "renamed-primary",
        &primary_pre_version,
    )
    .expect("rename must succeed on exact-path aliasing");
    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/renamed-primary.md")
    );
    assert!(new_path.is_file());
    // The sibling keeps its file path byte-identical.
    assert!(sibling_path.is_file(), "sibling must remain at its path");
    let sibling_text = fs::read_to_string(&sibling_path).unwrap();
    assert!(sibling_text.contains("Sibling"), "{sibling_text}");
    // The graph's backlinks of the renamed primary now resolve to the
    // renamed file (none in this test — the inbound check is asserted
    // below in a separate test).
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_with_no_op_target_returns_unchanged_version() {
    // Renaming to the same stem is a no-op — the file stays at its
    // original path and the version token is unchanged (no rewrite
    // triggers a write).
    let vault = init_vault("rename-noop");
    let doc = doc::create_doc_with(
        &vault,
        "changelog",
        "Stable",
        Some("# Stable\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_version = file_version(&doc.path);
    let stem = doc.path.file_stem().unwrap().to_str().unwrap();

    let same_path =
        doc::doc_rename_checked(&vault, &doc.path.display().to_string(), stem, &pre_version)
            .expect("noop rename must succeed");
    assert_eq!(same_path, doc.path);
    let after_version = file_version(&same_path);
    assert_eq!(after_version, pre_version, "noop must keep the version");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doc_rename guards: whitespace inside wikilink/markdown-link fields must
// not corrupt the rewriter byte offsets, unsafe stems must surface
// `DocError::InvalidStem` rather than `DocError::StaleVersion`, and a
// stale inbound file must abort the rename with no partial moves.
// ---------------------------------------------------------------------------

#[test]
fn doc_rename_preserves_whitespace_in_wikilink_target() {
    // The rewriter must preserve the original byte layout of wikilink
    // targets that contain internal whitespace: computing byte offsets
    // from a trimmed `link.target.len()` produces a corrupt slice.
    let vault = init_vault("rename-wikilink-ws");
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    // Inbound doc with internal whitespace inside the wikilink target,
    // alias, and surrounding wikilink delimiters — every form the
    // byte-offset arithmetic must handle.
    let inbound_body = "\
# Inbound A

links to [[  anchor  ]] in the same vault.

A wikilink with an alias and whitespace: [[  anchor  |  display  ]].
";
    let inbound_a =
        doc::create_doc_with(&vault, "doc", "Inbound A", Some(inbound_body), None::<&str>).unwrap();

    // The anchor's pre-version is captured but not separately checked
    // — the rename uses it directly via `doc_rename_checked`.
    let anchor_pre_version = file_version(&anchor.path);

    let new_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "renamed-anchor",
        &anchor_pre_version,
    )
    .expect("rename must succeed despite whitespace in targets");

    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/renamed-anchor.md")
    );

    let inbound_a_text = fs::read_to_string(&inbound_a.path).unwrap();
    // The byte layout around the target is preserved; only the target
    // substring changed to the new stem.
    assert!(
        inbound_a_text.contains("[[  renamed-anchor  ]]"),
        "whitespace inside wikilink target preserved, only the target changed: {inbound_a_text}"
    );
    assert!(
        inbound_a_text.contains("[[  renamed-anchor  |  display  ]]"),
        "whitespace around alias preserved: {inbound_a_text}"
    );
    // No leftover wikilink or markdown-link target pointing at the old
    // stem (`[[anchor]]`, `[x](anchor.md)`); the new stem is
    // `renamed-anchor` which contains the substring `anchor` — that's
    // expected and not a leftover.
    assert!(
        !inbound_a_text.contains("[[anchor]]"),
        "old stem must be gone from inbound: {inbound_a_text}"
    );
    assert!(
        !inbound_a_text.contains("[[anchor|"),
        "old stem must be gone from inbound: {inbound_a_text}"
    );
    assert!(
        !inbound_a_text.contains("](anchor.md)"),
        "old URI must be gone from inbound: {inbound_a_text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_preserves_whitespace_in_markdown_link_label_and_uri() {
    // The rewriter must preserve whitespace inside markdown-link labels
    // and URIs: computing byte offsets from a trimmed `link.label.len()`
    // / `link.uri.len()` corrupts the surrounding text.
    let vault = init_vault("rename-md-ws");
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let anchor_pre_version = file_version(&anchor.path);

    // Markdown link with whitespace in the label and URI plus an
    // optional title — every form the byte-offset arithmetic must handle.
    let inbound_body = "\
# Inbound M

plain link: [  hello  ](  anchor.md  ).

link with title: [  hi  ](  anchor.md  \"a title\").
";
    let inbound_m =
        doc::create_doc_with(&vault, "doc", "Inbound M", Some(inbound_body), None::<&str>).unwrap();

    let new_path = doc::doc_rename_checked(
        &vault,
        &anchor.path.display().to_string(),
        "renamed-anchor",
        &anchor_pre_version,
    )
    .expect("rename must succeed despite whitespace in labels/uris");

    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/renamed-anchor.md")
    );

    let inbound_m_text = fs::read_to_string(&inbound_m.path).unwrap();
    assert!(
        inbound_m_text.contains("[  hello  ](  ./renamed-anchor.md  )"),
        "whitespace inside label and URI preserved, destination canonical: {inbound_m_text}"
    );
    assert!(
        inbound_m_text.contains("[  hi  ](  ./renamed-anchor.md  \"a title\")"),
        "whitespace + title preserved, destination canonical: {inbound_m_text}"
    );
    // The old URI form `](anchor.md)` (with the closing paren) must
    // be gone — the new stem produces `renamed-anchor.md`; a leftover
    // `](anchor.md)` would mean the old URI was not replaced. We use
    // the closing paren to distinguish from the new stem (which
    // contains `anchor.md` as a substring).
    assert!(
        !inbound_m_text.contains("](anchor.md)"),
        "old URI form must be gone: {inbound_m_text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_rejects_unsafe_new_stem_with_invalid_stem_variant() {
    // Unsafe new stems must surface a dedicated caller-input error variant
    // (`DocError::InvalidStem`) so the agent retry loop fixes the input
    // rather than re-reading the doc. StaleVersion is reserved for
    // caller-token vs current doc.
    let vault = init_vault("rename-unsafe-variant");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Lonely",
        Some("# Lonely\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let pre_version = file_version(&doc.path);
    let original_path = doc.path.clone();

    // Whitespace + unsafe characters: caller-input error.
    let err = doc::doc_rename_checked(
        &vault,
        &doc.path.display().to_string(),
        "Unsafe Stem!",
        &pre_version,
    )
    .expect_err("unsafe stem must fail");
    assert!(
        matches!(err, DocError::InvalidStem { .. }),
        "expected DocError::InvalidStem, got: {err:?}"
    );

    // Leading dot: caller-input error.
    let err = doc::doc_rename_checked(
        &vault,
        &doc.path.display().to_string(),
        ".hidden",
        &pre_version,
    )
    .expect_err("leading-dot stem must fail");
    assert!(
        matches!(err, DocError::InvalidStem { .. }),
        "expected DocError::InvalidStem, got: {err:?}"
    );

    // Path separator: caller-input error.
    let err = doc::doc_rename_checked(
        &vault,
        &doc.path.display().to_string(),
        "sub/dir",
        &pre_version,
    )
    .expect_err("path-separator stem must fail");
    assert!(
        matches!(err, DocError::InvalidStem { .. }),
        "expected DocError::InvalidStem, got: {err:?}"
    );

    // Empty after slugify: caller-input error.
    let err = doc::doc_rename_checked(&vault, &doc.path.display().to_string(), "!!!", &pre_version)
        .expect_err("empty-after-slugify stem must fail");
    assert!(
        matches!(err, DocError::InvalidStem { .. }),
        "expected DocError::InvalidStem, got: {err:?}"
    );

    // The doc is at its original path; no rename happened.
    assert!(
        original_path.is_file(),
        "unsafe stem must NOT rename the file: {}",
        original_path.display()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_rename_aborts_when_inbound_file_is_externally_mutated() {
    // A rename that targets an inbound-link rewrite must abort loudly when
    // one of the inbound files is externally mutated between the version
    // snapshot and the per-file checked write. The target doc stays at its
    // original path; no partial moves occur.
    //
    // The abort is all-or-nothing: the plan captures a version per
    // inbound file, the batch re-validates every one of them before
    // writing, and a single stale token aborts with NO inbound file
    // written. Committing file by file would leave the earlier files
    // repointed at a path the blocked move never created.
    let vault = init_vault("rename-abort-stale-inbound");
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    // Two inbound docs; the second one is the abort victim.
    let source_a = doc::create_doc_with(
        &vault,
        "doc",
        "Source A",
        Some("# Source A\n\nlinks to [[anchor]]\n"),
        None::<&str>,
    )
    .unwrap();
    let source_b = doc::create_doc_with(
        &vault,
        "doc",
        "Source B",
        Some("# Source B\n\nlinks to [[anchor]]\n"),
        None::<&str>,
    )
    .unwrap();
    let source_a_before = fs::read_to_string(&source_a.path).unwrap();

    // The plan the rename builds: both files still link `anchor`, so both
    // are inbound with their own captured version token.
    let plan = doc::plan_inbound_rewrites_for_test(
        &vault,
        "docs/knowledge/anchor.md",
        "docs/knowledge/renamed-anchor.md",
    )
    .expect("plan must build");
    assert_eq!(
        plan.len(),
        2,
        "both inbound files must be planned: {plan:?}"
    );

    // External mutation of Source B invalidates its captured version.
    // The mutation happens AFTER the plan is captured, so the plan still
    // holds Source B's pre-mutation token.
    let source_b_text = fs::read_to_string(&source_b.path).unwrap();
    fs::write(
        &source_b.path,
        source_b_text.replace("links to [[anchor]]", "external edit"),
    )
    .unwrap();

    // The abort path: applying the plan aborts on the stale Source B
    // version, and NOTHING is written — Source A included.
    let err = doc::apply_inbound_rewrites_for_test(&vault, &plan)
        .expect_err("stale inbound version must abort the rewrite");
    let message = err.to_string();
    assert!(
        matches!(
            err,
            DocError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
        ),
        "expected the failed precondition class, got: {err:?}"
    );
    assert!(
        message.to_lowercase().contains("stale"),
        "abort error must mention stale: {message}"
    );

    // Source A was NOT rewritten — the batch writes nothing on abort.
    assert_eq!(
        fs::read_to_string(&source_a.path).unwrap(),
        source_a_before,
        "the first inbound file must be untouched on abort"
    );
    // Source B's external edit persists — the seam never wrote a
    // rewrite to Source B either.
    let source_b_text = fs::read_to_string(&source_b.path).unwrap();
    assert!(
        source_b_text.contains("external edit"),
        "Source B must keep its external edit (abort path never wrote): {source_b_text}"
    );
    // No partial moves: the anchor (target doc) must remain at its
    // original path. The dispatch contract is "the rename does not
    // happen" — the per-file checked writes are an inbound-link
    // rewriting step, not the rename itself; the rename step never
    // runs after an inbound-rewrite abort.
    assert!(
        anchor.path.is_file(),
        "anchor must remain at its original path: {}",
        anchor.path.display()
    );
    assert!(
        !vault
            .docs_dir()
            .join("knowledge/renamed-anchor.md")
            .is_file(),
        "new path must NOT exist on abort"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Read-side version-token contract.
//
// Every read-side helper that returns a doc/issue body MUST return the
// SHA-256 version token of the doc's current bytes
// (`edit_batch::version_for(to_markdown())`) so the caller can thread
// it into a subsequent mutating call. The contract covers
// `doc::read_doc` + the version-token identity (`Doc::version()` ==
// `version_for(text)` of the on-disk file), and the end-to-end
// read → version → mutate loop.
//
// Read is a snapshot: callers MUST NOT supply a version on read, and
// the read MUST NOT require one (no mandatory token, no internal
// fresh-version substitution).
// ---------------------------------------------------------------------------

/// `Doc::version()` matches `version_for(text)` of the on-disk bytes —
/// the parity the read-side contract requires (a mutator that
/// validates the returned token against the file must succeed when
/// nothing changed).
#[test]
fn doc_version_matches_file_bytes_after_read() {
    let vault = init_vault("doc-version-file-match");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Version match",
        Some("# Version match\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    let text = fs::read_to_string(&doc.path).unwrap();
    let expected = nask_core::edit_batch::version_for(&text);

    let read = doc::read_doc(&vault, &doc.path.display().to_string()).unwrap();
    assert_eq!(
        read.version(),
        expected,
        "Doc::version() must equal version_for(text) of the on-disk bytes"
    );
}

/// The end-to-end read → version → mutate loop closes cleanly: the
/// token returned by `doc::read_doc` binds a `doc_line_replace`
/// against the same bytes without a `StaleVersion` error.
#[test]
fn read_version_binds_a_subsequent_mutate() {
    // The read token is the same shape every mutator validates against, so
    // the loop closes without an error.
    let vault = init_vault("read-version-binds-mutate");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Round trip",
        Some(
            "# Round trip\n\n## Summary\n\nfirst summary\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
        ),
        None::<&str>,
    )
    .unwrap();

    let read = doc::read_doc(&vault, &doc.path.display().to_string()).unwrap();
    let token = read.version();

    // Use the unified `line_edit_with_op` (the line seam routed through
    // the versioned batch): the anchor substring "first summary" is unique
    // in the doc, so it resolves to a single body line and the mutate
    // succeeds against the read token.
    let result = nask_core::unified::line_edit_with_op(
        &vault,
        &doc.path.display().to_string(),
        &token,
        nask_core::unified::LineEditOp::replace(
            Some("first summary".to_string()),
            None,
            "rewritten summary\n".to_string(),
        ),
    )
    .expect("edit accepts read token");
    assert!(result.changed);
    assert!(
        result.version.starts_with("sha256:"),
        "new version: {result:?}"
    );
    assert_ne!(result.version, token, "token must advance after the write");
    fs::remove_dir_all(&vault.root).ok();
}

/// Read → mutate with the ORIGINAL token after an external change
/// fails loudly with the typed `precondition_failed` guidance (the same
/// preflight every mutating seam enforces).
#[test]
fn read_version_is_stale_after_external_change_and_mutate_fails() {
    // An external mutation makes the read-supplied token stale; a
    // subsequent mutate with that token fails loudly before any byte is
    // touched, naming the new current token (the caller re-reads and
    // retries).
    let vault = init_vault("read-version-stale-mutate");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Stale round trip",
        Some(
            "# Stale round trip\n\n## Summary\n\nbody\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
        ),
        None::<&str>,
    )
    .unwrap();

    let read = doc::read_doc(&vault, &doc.path.display().to_string()).unwrap();
    let token = read.version();

    // External edit while the caller holds the read token.
    let original = fs::read_to_string(&doc.path).unwrap();
    let external = original.replace("body", "external edit");
    fs::write(&doc.path, &external).unwrap();

    let err = nask_core::unified::line_edit_with_op(
        &vault,
        &doc.path.display().to_string(),
        &token,
        nask_core::unified::LineEditOp::replace(
            Some("body".to_string()),
            None,
            "rewritten body\n".to_string(),
        ),
    )
    .expect_err("stale token must fail");
    let message = err.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    // The bytes on disk must equal the external edit — no partial
    // write happened.
    assert_eq!(fs::read_to_string(&doc.path).unwrap(), external);
    fs::remove_dir_all(&vault.root).ok();
}

/// `Doc::version()` is stable across a no-op re-read of the same file
/// (read is a snapshot; the same bytes hash to the same token).
#[test]
fn doc_version_is_stable_across_no_op_reads() {
    let vault = init_vault("doc-version-stable");
    let doc = doc::create_doc_with(
        &vault,
        "doc",
        "Stable",
        Some("# Stable\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();

    let first = doc::read_doc(&vault, &doc.path.display().to_string()).unwrap();
    let second = doc::read_doc(&vault, &doc.path.display().to_string()).unwrap();
    assert_eq!(first.version(), second.version());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The stale-version error names the caller's token ("you sent") and the
// current one — an inverted "expected X, current Y" phrasing would invite
// the misread that the failed token is the wanted one. Both tokens ride
// every StaleVariant.
// ---------------------------------------------------------------------------

#[test]
fn stale_doc_write_error_names_the_sender_token() {
    let vault = init_vault("doc-half");
    let doc = doc::create_doc(&vault, "doc", "Stale doc", None).unwrap();

    let err = doc::write_doc_text_checked(
        &vault,
        doc.path.display().to_string().as_str(),
        "sha256:stale-token",
        "# replaced\n",
    )
    .expect_err("stale write must fail");
    let message = err.to_string();
    assert!(message.contains("you sent sha256:stale-token"), "{message}");
    assert!(message.contains("current is"), "{message}");
    assert!(
        !message.contains("expected"),
        "the inverted phrasing must be gone: {message}"
    );
}

#[test]
fn stale_doc_rename_error_names_the_sender_token() {
    let vault = init_vault("rename-half");
    let doc = doc::create_doc(&vault, "doc", "Rename stale", None).unwrap();
    let err = doc::doc_rename_checked(
        &vault,
        doc.path.display().to_string().as_str(),
        "renamed-doc",
        "sha256:stale-token",
    )
    .expect_err("stale rename must fail");
    let message = err.to_string();
    assert!(message.contains("you sent sha256:stale-token"), "{message}");
    assert!(message.contains("current is"), "{message}");
    assert!(
        !message.contains("expected"),
        "the inverted phrasing must be gone: {message}"
    );
}

// ---------------------------------------------------------------------------
// Byte stability: every doc write path ends with exactly one final newline
// (no trailing whitespace, no trailing blank lines).
// ---------------------------------------------------------------------------

/// Assert the file ends with exactly one newline (no trailing blank
/// lines, no trailing whitespace) and carries no runs of 3+ newlines
/// anywhere (MD012 class: blank-line runs must never survive a write,
/// including inside the managed `<details>` tail).
fn assert_single_trailing_newline(path: &std::path::Path, context: &str) {
    let text = fs::read_to_string(path).unwrap();
    assert!(
        text.ends_with('\n'),
        "{context}: file must end with a newline, got {:?}",
        text.chars().rev().take(12).collect::<String>()
    );
    let trimmed = text.trim_end();
    assert_eq!(
        text.len(),
        trimmed.len() + 1,
        "{context}: file must end with exactly one newline, got tail {:?}",
        text.chars().rev().take(16).collect::<String>()
    );
    assert!(
        !text.contains("\n\n\n"),
        "{context}: blank-line runs must not survive a write, got tail {:?}",
        text.chars().rev().take(40).collect::<String>()
    );
}

#[test]
fn create_body_override_ends_with_exactly_one_newline() {
    // `history: false` removes the auto-History append that trims the
    // tail — the create path's own normalization must still hold.
    let vault = init_vault("format-override");
    write_doc_sections_config(&vault, "doc_sections:\n  runbook:\n    history: false\n");
    let doc = doc::create_doc(
        &vault,
        "runbook",
        "Dirty Override",
        Some("body line\n\n   \n\t\n"),
    )
    .unwrap();
    assert_single_trailing_newline(&doc.path, "create body_override");
}

#[test]
fn create_template_body_ends_with_exactly_one_newline() {
    let vault = init_vault("format-template");
    let doc = doc::create_doc(&vault, "doc", "Clean Template", None).unwrap();
    assert_single_trailing_newline(&doc.path, "create template");
}

#[test]
fn import_normalizes_trailing_blank_lines() {
    let vault = init_vault("format-import");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("imported-dirty.md");
    fs::write(
        &path,
        "---\ntitle: Imported Dirty\n---\n\nSome text.\n\n\n   \n",
    )
    .unwrap();
    doc::import_doc(&vault, &path, false).unwrap();
    assert_single_trailing_newline(
        &vault.docs_dir().join("knowledge/imported-dirty.md"),
        "doc import",
    );
}

#[test]
fn full_replacement_write_normalizes_a_dirty_tail() {
    let vault = init_vault("format-rewrite");
    let doc = doc::create_doc(&vault, "doc", "Rewrite Tail", None).unwrap();
    // Hand-edit: append trailing blank lines + a whitespace-only line.
    let mut text = fs::read_to_string(&doc.path).unwrap();
    text.push_str("\n\n  \n");
    fs::write(&doc.path, &text).unwrap();
    doc::write_doc_text(&vault, doc.path.display().to_string().as_str(), &text).unwrap();
    assert_single_trailing_newline(&doc.path, "write_doc_text over dirty tail");
}

#[test]
fn element_op_batch_write_normalizes_a_dirty_tail() {
    // A doc that has run the full op battery (item/callout/codeblock/
    // details/related/wikilink/link/comment), a hand-appended dirty tail,
    // then a frontmatter_set op — the write must end with exactly one
    // newline.
    let vault = init_vault("format-batch");
    let doc = doc::create_doc(&vault, "doc", "Batch Tail", None).unwrap();
    let reference = doc.path.display().to_string();

    let ops_for = |ops: Vec<nask_core::element_ops::ElementOp>, step: &str| {
        let current = doc::read_doc(&vault, reference.as_str()).unwrap();
        let version = current.version();
        let outcome = nask_core::unified::edit_elements(
            &vault,
            reference.as_str(),
            &version,
            &ops,
            false,
            false,
        )
        .unwrap_or_else(|error| panic!("{step}: {error}"));
        assert_single_trailing_newline(&doc.path, step);
        outcome
    };

    ops_for(
        vec![nask_core::element_ops::ElementOp::ItemAdd(
            nask_core::element_ops::ItemAddOp {
                path: vec!["Batch Tail".to_string(), "Summary".to_string()],
                item: "an item".to_string(),
                bullet: None,
            },
        )],
        "item add",
    );
    ops_for(
        vec![nask_core::element_ops::ElementOp::CalloutAdd(
            nask_core::element_ops::CalloutAddOp {
                path: vec!["Batch Tail".to_string(), "Summary".to_string()],
                kind: "note".to_string(),
                text: "a callout".to_string(),
            },
        )],
        "callout add",
    );
    ops_for(
        vec![nask_core::element_ops::ElementOp::CodeblockAdd(
            nask_core::element_ops::CodeblockAddOp {
                index: None,
                lang: Some("rust".to_string()),
                content: "fn main() {}".to_string(),
                path: Vec::new(),
            },
        )],
        "codeblock add",
    );
    ops_for(
        vec![nask_core::element_ops::ElementOp::DetailsAdd(
            nask_core::element_ops::DetailsAddOp {
                index: None,
                summary: "folded".to_string(),
                content: "hidden text".to_string(),
            },
        )],
        "details add",
    );
    ops_for(
        vec![nask_core::element_ops::ElementOp::CommentAdd(
            nask_core::element_ops::CommentAddOp {
                body: "a comment".to_string(),
                reply_to: None,
            },
        )],
        "comment add",
    );

    // Hand-edit: append trailing blank lines + a whitespace-only line.
    let mut text = fs::read_to_string(&doc.path).unwrap();
    text.push_str("\n\n  \n");
    fs::write(&doc.path, &text).unwrap();

    ops_for(
        vec![nask_core::element_ops::ElementOp::FrontmatterSet(
            nask_core::element_ops::FrontmatterSetOp {
                field: "field".to_string(),
                value: "value".to_string(),
                string: Some(false),
            },
        )],
        "frontmatter set over dirty tail",
    );
}

// ---------------------------------------------------------------------------
// Per-region preservation on a CRLF document
// ---------------------------------------------------------------------------

/// A frontmatter mutation on a CRLF document re-serializes only the
/// frontmatter block (canonical LF) and preserves the body bytes — the
/// per-region shape the multi-platform policy documents.
#[test]
fn frontmatter_set_on_crlf_document_keeps_lf_block_and_crlf_body() {
    let vault = init_vault("crlf-frontmatter");
    let doc = doc::create_doc(&vault, "doc", "CRLF Frontmatter", None).unwrap();
    let reference = doc.path.display().to_string();

    // A Windows toolchain wrote the whole document in CRLF.
    let original = fs::read_to_string(&doc.path).unwrap();
    let crlf = original.replace("\r\n", "\n").replace('\n', "\r\n");
    assert!(crlf.starts_with("---\r\n"), "precondition: CRLF fences");
    fs::write(&doc.path, &crlf).unwrap();

    // The body bytes after the closing fence, for the byte-identity check.
    let after_open = crlf.strip_prefix("---\r\n").expect("opening fence");
    let (_, body_tail) = after_open.split_once("\r\n---\r\n").expect("closing fence");
    assert!(body_tail.contains("\r\n"), "precondition: the body is CRLF");

    let current = doc::read_doc(&vault, reference.as_str()).unwrap();
    let ops = vec![nask_core::element_ops::ElementOp::FrontmatterSet(
        nask_core::element_ops::FrontmatterSetOp {
            field: "owner".to_string(),
            value: "alice".to_string(),
            string: Some(false),
        },
    )];
    nask_core::unified::edit_elements(
        &vault,
        reference.as_str(),
        &current.version(),
        &ops,
        false,
        false,
    )
    .expect("frontmatter set on a CRLF document");

    let after = fs::read_to_string(&doc.path).unwrap();
    let (frontmatter, body_region) = after
        .split_once("\n---\n")
        .expect("canonical closing fence");
    assert!(
        !frontmatter.contains('\r'),
        "the frontmatter block must be canonical LF: {frontmatter:?}"
    );
    // The mutation re-renders the managed History tail (it appends the
    // update entry); everything before it is the unmanaged body, and those
    // bytes — CRLF terminators included — must survive verbatim. The
    // canonical render separates the fence from the body with one LF blank.
    assert!(body_region.starts_with('\n'), "canonical fence separation");
    let unmanaged_end = body_region
        .rfind("<details>")
        .expect("managed History tail");
    let unmanaged = &body_region[1..unmanaged_end];
    let original_unmanaged =
        &body_tail[..body_tail.rfind("<details>").expect("managed History tail")];
    assert_eq!(
        unmanaged, original_unmanaged,
        "the unmanaged body bytes must be preserved verbatim"
    );
    assert!(
        unmanaged.contains("\r\n"),
        "the unmanaged body keeps its CRLF terminators: {unmanaged:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Template placeholders are never persisted into created docs'
// frontmatter — substituted when the context provides them, dropped
// otherwise.
// ---------------------------------------------------------------------------

fn frontmatter_text(path: &std::path::Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    let rest = text.strip_prefix("---\n").unwrap_or(&text);
    match rest.find("\n---") {
        Some(end) => rest[..end].to_string(),
        None => String::new(),
    }
}

#[test]
fn research_note_create_drops_placeholder_frontmatter() {
    let vault = init_vault("research-placeholder-drop");
    let doc = doc::create_doc(&vault, "research-note", "Placeholder probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("<agent-handle-or-role>"),
        "the researcher placeholder must not persist: {fm}"
    );
    assert!(
        !fm.contains("HIGH | MEDIUM | LOW"),
        "the confidence placeholder must not persist: {fm}"
    );
    assert!(
        !fm.contains("researcher:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
    assert!(
        !fm.contains("<tag-1>"),
        "placeholder list items must not persist: {fm}"
    );
}

#[test]
fn research_note_create_substitutes_context_values() {
    let vault = init_vault("research-context-subst");
    let doc = doc::create_doc_with_fields(
        &vault,
        "research-note",
        "Context probe",
        None,
        None,
        &[
            (
                "researcher".to_string(),
                serde_yaml::Value::String("alice".to_string()),
            ),
            (
                "confidence".to_string(),
                serde_yaml::Value::String("HIGH".to_string()),
            ),
        ],
    )
    .unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(fm.contains("researcher: \"alice\""), "{fm}");
    assert!(fm.contains("confidence: \"HIGH\""), "{fm}");
    assert!(!fm.contains("<agent-handle-or-role>"), "{fm}");
}

#[test]
fn doc_create_drops_angle_bracket_frontmatter_placeholders() {
    // The `doc` template ships `audience: <who this note is for>`.
    let vault = init_vault("doc-placeholder-drop");
    let doc = doc::create_doc(&vault, "doc", "Audience probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("audience:"),
        "the angle-bracket audience placeholder must not persist: {fm}"
    );
}

// ---------------------------------------------------------------------------
// The instructional-prose placeholder class — a cardinal "N sentence(s)"
// scaffold ("One sentence: …", "Two to three sentences summarizing …") —
// is template scaffolding like the angle-bracket and pipe-choice shapes,
// never a real default. Real prose defaults (template_source, glossary
// descriptions) do not start with a cardinal + "sentence(s)" and must
// persist.
// ---------------------------------------------------------------------------

#[test]
fn research_note_create_drops_prose_placeholder_description() {
    let vault = init_vault("research-prose-placeholder");
    let doc = doc::create_doc(&vault, "research-note", "Prose probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("Two to three sentences summarizing"),
        "the research-note prose placeholder must not persist: {fm}"
    );
    assert!(
        !fm.contains("description:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
    // The strip is frontmatter-only: body placeholders stay (the
    // user-fillable scaffold).
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("<One paragraph:"),
        "body placeholders are the user-fillable scaffold: {text}"
    );
}

#[test]
fn postmortem_create_drops_prose_placeholder_description() {
    let vault = init_vault("postmortem-prose-placeholder");
    let doc = doc::create_doc(&vault, "postmortem", "PM probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("Two to three sentences summarizing"),
        "the postmortem prose placeholder must not persist: {fm}"
    );
}

#[test]
fn doc_create_keeps_real_prose_defaults() {
    // No-over-strip guard: the glossary description is a real default
    // (and contains the word "One" mid-prose) — it must persist.
    let vault = init_vault("real-prose-keep");
    let doc = doc::create_doc(&vault, "glossary", "Real prose probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        fm.contains("Canonical glossary of domain terms"),
        "a real prose default must persist: {fm}"
    );
}

// ---------------------------------------------------------------------------
// The pipe-choice signature is the pipe-separated SHAPE, not the case of
// the choices — lowercase (sev1 | sev2) and digit-bearing (P1 | P2)
// choice scaffolds are placeholders too. An ALL-CAPS-only guard would
// miss them; the strip only applies to template defaults pre-merge.
// ---------------------------------------------------------------------------

#[test]
fn postmortem_create_drops_lowercase_pipe_choice_severity() {
    let vault = init_vault("postmortem-pipe-choice");
    let doc = doc::create_doc(&vault, "postmortem", "Sev probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("sev1 | sev2"),
        "the lowercase pipe-choice scaffold must not persist: {fm}"
    );
    assert!(
        !fm.contains("severity:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
}

#[test]
fn changelog_create_drops_lowercase_pipe_choice_versioning_scheme() {
    let vault = init_vault("changelog-pipe-choice");
    let doc = doc::create_doc(&vault, "changelog", "Ver probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("semver | calver"),
        "the lowercase pipe-choice scaffold must not persist: {fm}"
    );
    assert!(
        !fm.contains("versioning_scheme:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
}

#[test]
fn protocol_create_drops_lowercase_pipe_choice_severity() {
    let vault = init_vault("protocol-pipe-choice");
    let doc = doc::create_doc(&vault, "protocol", "Proto probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("low | medium"),
        "the lowercase pipe-choice scaffold must not persist: {fm}"
    );
    assert!(
        !fm.contains("severity:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
}

#[test]
fn runbook_create_drops_digit_pipe_choice_severity() {
    // Same class, digit-bearing branch: `P1 | P2 | P3 | P4` would fail an
    // all-uppercase guard on the digits even though every choice is
    // uppercase — the shape, not the case, is the signature.
    let vault = init_vault("runbook-digit-pipe-choice");
    let doc = doc::create_doc(&vault, "runbook", "RB sev probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("P1 | P2"),
        "the digit-bearing pipe-choice scaffold must not persist: {fm}"
    );
    assert!(
        !fm.contains("severity:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
}

// ---------------------------------------------------------------------------
// The date-scaffold shape — a literal `YYYY-MM-DD` fill-in
// (`next_review_due: "YYYY-MM-DD"`, `incident_date: "YYYY-MM-DD"`) — is
// the same placeholder class as the angle/pipe/cardinal scaffolds: a
// fill-in the template cannot know, never a real default.
// Real dates (digits, e.g. 2026-09-03) are not scaffold-shaped and
// persist; the strip stays frontmatter-only and template-defaults-only.
// ---------------------------------------------------------------------------

#[test]
fn runbook_create_drops_date_scaffold_frontmatter() {
    let vault = init_vault("runbook-date-scaffold");
    let doc = doc::create_doc(&vault, "runbook", "RB date probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("YYYY-MM-DD"),
        "the date scaffold must not persist: {fm}"
    );
    for key in ["last_tested:", "last_reviewed:", "next_review_due:"] {
        assert!(
            !fm.contains(key),
            "a scaffold-only date field is dropped, not emptied: {fm}"
        );
    }
}

#[test]
fn adr_and_postmortem_lite_drop_date_scaffold_frontmatter() {
    let vault = init_vault("adr-date-scaffold");
    let adr = doc::create_doc(&vault, "adr", "ADR date probe", None).unwrap();
    let fm = frontmatter_text(&adr.path);
    assert!(
        !fm.contains("YYYY-MM-DD"),
        "adr review-date scaffolds must not persist: {fm}"
    );
    assert!(!fm.contains("last_reviewed:"), "{fm}");
    assert!(!fm.contains("next_review_due:"), "{fm}");

    let lite = doc::create_doc(&vault, "postmortem-lite", "PML date probe", None).unwrap();
    let fm = frontmatter_text(&lite.path);
    assert!(
        !fm.contains("YYYY-MM-DD"),
        "the incident-date scaffold must not persist: {fm}"
    );
    assert!(!fm.contains("incident_date:"), "{fm}");
}

#[test]
fn date_fields_with_context_values_persist() {
    // --field values merge AFTER the strip: a real date the caller
    // supplies is never placeholder-stripped.
    let vault = init_vault("date-context-fields");
    let doc = doc::create_doc_with_fields(
        &vault,
        "runbook",
        "RB field date",
        None,
        None,
        &[(
            "next_review_due".to_string(),
            serde_yaml::Value::String("2026-09-03".to_string()),
        )],
    )
    .unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        fm.contains("next_review_due: \"2026-09-03\"")
            || fm.contains("next_review_due: 2026-09-03"),
        "a context date must persist: {fm}"
    );
}

#[test]
fn date_literal_in_body_prose_survives() {
    // The strip is frontmatter-only: a literal date in body prose is
    // content, never a scaffold, and must survive untouched.
    let vault = init_vault("body-date-literal");
    let doc = doc::create_doc(
        &vault,
        "doc",
        "Body date probe",
        Some("First verified on 2026-09-03; reviewed again on 2026-09-30."),
    )
    .unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("2026-09-03") && text.contains("2026-09-30"),
        "body dates are content and must survive: {text}"
    );
}

// ---------------------------------------------------------------------------
// Angle-bracket tokens EMBEDDED in longer template defaults
// (`… for <situation> in <service>.`) are placeholders too — the
// whole-value anchor misses them. Real prose containing `<` (comparisons,
// URL autolinks) must survive: only the tight lowercase fill-in-token
// shape strips.
// ---------------------------------------------------------------------------

#[test]
fn runbook_create_drops_embedded_angle_tokens_in_description() {
    let vault = init_vault("runbook-embedded-token");
    let doc = doc::create_doc(&vault, "runbook", "RB desc probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("<situation>"),
        "the embedded angle-bracket token must not persist: {fm}"
    );
    assert!(
        !fm.contains("description:"),
        "a placeholder-only field is dropped, not emptied: {fm}"
    );
}

#[test]
fn research_brief_create_drops_embedded_angle_token_in_trigger() {
    let vault = init_vault("brief-embedded-token");
    let doc = doc::create_doc(&vault, "research-brief", "Brief probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("trigger:"),
        "the choice scaffold ending in an embedded <other> token must not persist: {fm}"
    );
}

#[test]
fn api_reference_create_drops_embedded_angle_tokens_in_path() {
    let vault = init_vault("api-embedded-token");
    let doc = doc::create_doc(&vault, "api-reference", "API probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        !fm.contains("path:"),
        "the embedded <resource>/<action> tokens must not persist: {fm}"
    );
}

#[test]
fn template_default_keeps_real_prose_with_angle_brackets() {
    // No-over-strip guard: real prose containing `<` — a comparison and a
    // URL autolink — is content, not a scaffold, and must persist.
    let vault = init_vault("real-prose-angle-keep");
    let shadow = vault.root.join(".nask/templates/docs/doc");
    fs::create_dir_all(&shadow).unwrap();
    fs::write(
        shadow.join("doc.md"),
        "---\ntitle: \"{{ title }}\"\ntype: doc\nreference: \"Use a < b comparison; see <https://example.com> for details.\"\n---\n\n# {{ title }}\n",
    )
    .unwrap();
    let doc = doc::create_doc(&vault, "doc", "Real angle probe", None).unwrap();
    let fm = frontmatter_text(&doc.path);
    assert!(
        fm.contains("Use a < b comparison; see <https://example.com> for details."),
        "real prose containing angle brackets must persist: {fm}"
    );
}

// ---------------------------------------------------------------------------
// The category param feeds the mandatory category field and runs the same
// loud validation as `doc category set`.
// ---------------------------------------------------------------------------

#[test]
fn research_note_category_param_fills_the_mandatory_field() {
    let vault = init_vault("research-category-param");
    let doc = doc::create_doc_with(
        &vault,
        "research-note",
        "Category param",
        None,
        Some("tooling"),
    )
    .unwrap();
    assert_eq!(doc.field_str("category").as_deref(), Some("tooling"));
    assert!(
        doc.path
            .starts_with(vault.docs_dir().join("research").join("tooling")),
        "the doc lands in the category subdir: {}",
        doc.path.display()
    );
}

#[test]
fn research_note_category_param_fills_the_mandatory_field_with_body_override() {
    // With a body override the template is skipped, so its
    // `category: "{{ category }}"` frontmatter never reaches the mandatory
    // chain. The explicit `category` parameter must satisfy the field on
    // that route too; the `fields`-map route feeds the same effective
    // value.
    let vault = init_vault("category-body-override");
    let body = "# Body Override Note\n\n### Summary\n\ns\n";
    let doc = doc::create_doc_with_fields(
        &vault,
        "research-note",
        "Body Override Note",
        Some(body),
        Some("tooling"),
        &[],
    )
    .unwrap();
    assert_eq!(doc.field_str("category").as_deref(), Some("tooling"));
    assert!(
        doc.path
            .starts_with(vault.docs_dir().join("research").join("tooling")),
        "the doc lands in the category subdir: {}",
        doc.path.display()
    );

    // The fields-map route keeps working and its explicit value is the
    // effective category (user intent beats the `projects` default).
    let doc = doc::create_doc_with_fields(
        &vault,
        "research-note",
        "Fields Route Note",
        Some(body),
        None,
        &[(
            "category".to_string(),
            serde_yaml::Value::String("standards".to_string()),
        )],
    )
    .unwrap();
    assert_eq!(doc.field_str("category").as_deref(), Some("standards"));
    assert!(
        doc.path
            .starts_with(vault.docs_dir().join("research").join("standards")),
        "the fields-map value drives the subdir: {}",
        doc.path.display()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn missing_mandatory_field_without_a_source_still_errors() {
    // The honest error must survive when a declared mandatory field truly
    // has no source (no `--field`, no template default, no derived value).
    let vault = init_vault("mandatory-honest-error");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\n",
    )
    .unwrap();
    let error = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Needs owner",
        Some("# Needs owner\n\nbody\n"),
        None,
        &[],
    )
    .expect_err("an unsourced mandatory field must still error");
    assert!(
        error.to_string().contains("owner"),
        "the error names the missing field: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn research_note_category_param_rejects_invalid_category_names() {
    let vault = init_vault("research-category-invalid");
    for bad in ["a b", "..", "/etc"] {
        let error = doc::create_doc_with(&vault, "research-note", "Bad cat", None, Some(bad))
            .expect_err("invalid category must be rejected loudly");
        assert!(
            error.to_string().contains(bad),
            "the error names the category: {error}"
        );
    }
}

// ---------------------------------------------------------------------------
// History serializes as a TIGHT list — no blank lines between entries,
// on docs and issues.
// ---------------------------------------------------------------------------

/// The History section bytes of a doc file.
fn history_section(path: &std::path::Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    let start = text.find("## History").expect("History section present");
    text[start..].to_string()
}

#[test]
fn history_appends_stay_tight_on_docs() {
    // The auto `## History` list must not grow blank-line separated
    // (loose) entries across successive writes.
    let vault = init_vault("history-tight");
    let doc = doc::create_doc(&vault, "doc", "Tight history", None).unwrap();
    let mut last_version = doc.version();
    for i in 0..3 {
        let read = doc::read_doc(&vault, doc.path.display().to_string().as_str()).unwrap();
        let body = format!("{}\n\n## Rapid {i}\n\nbody {i}\n", read.doc.body);
        let written = doc::write_doc_body_checked(
            &vault,
            doc.path.display().to_string().as_str(),
            &last_version,
            &body,
        )
        .expect("write must land");
        last_version = written.version();
    }
    let history = history_section(&doc.path);
    let entries = history
        .lines()
        .filter(|line| line.starts_with("- "))
        .count();
    assert_eq!(entries, 4, "created + 3 updated entries: {history}");
    let lines = history.lines().collect::<Vec<_>>();
    let blank_between_entries = lines.windows(3).any(|triple| {
        triple[0].starts_with("- ") && triple[1].trim().is_empty() && triple[2].starts_with("- ")
    });
    assert!(
        !blank_between_entries,
        "no blank line may sit between History entries: {history}"
    );
}

#[test]
fn loose_history_tightens_on_the_next_write() {
    // A doc carrying blank-line-separated History entries (legacy shape)
    // is normalized on the next changed write (write canonical).
    let vault = init_vault("history-tighten");
    let doc = doc::create_doc(&vault, "doc", "Loose history", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    let loose_fixture = text.replacen(
        "- ",
        "- 2026-01-01T00:00:00Z created\n\n- 2026-01-02T00:00:00Z updated\n\n- 2026-01-03T00:00:00Z updated",
        1,
    );
    fs::write(&doc.path, &loose_fixture).unwrap();
    let current = doc::read_doc(&vault, doc.path.display().to_string().as_str()).unwrap();
    let body = format!(
        "{}\n\n## Legacy\n\nnote\n",
        current.doc.body.trim_end_matches('\n')
    );
    doc::write_doc_body_checked(
        &vault,
        doc.path.display().to_string().as_str(),
        &current.version(),
        &body,
    )
    .expect("write must land");
    let history = history_section(&doc.path);
    let lines = history.lines().collect::<Vec<_>>();
    let blank_between_entries = lines.windows(3).any(|triple| {
        triple[0].starts_with("- ") && triple[1].trim().is_empty() && triple[2].starts_with("- ")
    });
    assert!(
        !blank_between_entries,
        "the next write must tighten a loose History list: {history}"
    );
}

// ---------------------------------------------------------------------------
// Canonical quoting by default: docs writes emit double-quoted string
// scalars for every frontmatter field.
// ---------------------------------------------------------------------------

/// A freshly created doc stores every string frontmatter value quoted —
/// ids, timestamps, title, type, and template defaults alike.
#[test]
fn created_doc_frontmatter_quotes_all_string_values() {
    let vault = init_vault("quote-policy-create");
    let doc = doc::create_doc(&vault, "doc", "Shape Probe: nested", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();

    let id = doc::read_doc(&vault, doc.path.display().to_string().as_str())
        .unwrap()
        .field_str("id")
        .unwrap();
    assert!(text.contains(&format!("id: \"{id}\"")), "{text}");
    assert!(
        text.contains("title: \"Shape Probe: nested\""),
        "colon-bearing title must be double-quoted: {text}"
    );
    assert!(text.contains("type: \"doc\""), "{text}");
    assert!(
        text.contains("created: \""),
        "timestamp must be quoted: {text}"
    );
    assert!(text.contains("updated: \""), "{text}");
    // The raw frontmatter block carries no bare string scalar: every
    // `key: value` line either quotes the value or holds a typed scalar
    // (number/bool/null, empty `[]`/`{}`).
    let frontmatter = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(block, _)| block)
        .expect("frontmatter block");
    for line in frontmatter.lines() {
        if line.starts_with("  ") || line.starts_with("- ") || line.trim().is_empty() {
            continue;
        }
        let (_, value) = line.split_once(": ").expect("key: value line");
        let parsed: serde_yaml::Value = serde_yaml::from_str(value)
            .unwrap_or_else(|error| panic!("value line must parse: {line}: {error}"));
        if parsed.is_string() {
            assert!(
                value.starts_with('"'),
                "unquoted string scalar in canonical doc frontmatter: {line}"
            );
        }
    }
}

/// The doc write path re-renders the whole frontmatter canonically and is
/// idempotent: a second write keeps the same quoted bytes (no churn).
#[test]
fn doc_frontmatter_write_is_quoted_and_stable() {
    let vault = init_vault("quote-policy-write");
    let doc = doc::create_doc(&vault, "doc", "Quoted", None).unwrap();
    let canonical = fs::read_to_string(&doc.path).unwrap();

    let active = nask_core::parse::set_frontmatter_key(&canonical, "status", "active")
        .expect("status set succeeds");
    assert!(active.contains("status: \"active\""), "{active}");
    let back = nask_core::parse::set_frontmatter_key(&active, "status", "draft")
        .expect("status reset succeeds");
    assert_eq!(
        back, canonical,
        "render(parse(canonical)) must be a fixed point"
    );
}
