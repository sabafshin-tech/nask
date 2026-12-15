// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Tests for shared target resolution and managed-field policy.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

use nask_core::doc;
use nask_core::edit_batch::Snapshot;
use nask_core::issue;
use nask_core::schema::SchemaError;
use nask_core::target::{
    FieldClass, ManagedSection, ProtectedRangeKind, ProtectionContext, RegisterMembership, Target,
    TargetError, TargetKind, classify_field, classify_field_for, classify_section,
    protected_ranges, protected_ranges_for, register_membership, registered_reference, resolve,
    resolve_doc,
};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-target-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

fn imported_doc(vault: &Vault, title: &str) -> doc::Doc {
    doc::create_doc(vault, "doc", title, None).unwrap()
}

/// A docs-tree document's protection context: a doc, not in the register.
const fn doc_context() -> ProtectionContext {
    ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Unregistered)
}

/// A live issue's protection context: an issue, not in the register.
const fn issue_context() -> ProtectionContext {
    ProtectionContext::new(TargetKind::LiveIssue, RegisterMembership::Unregistered)
}

/// Plain Markdown's protection context: no managed section either way.
const fn plain_context() -> ProtectionContext {
    ProtectionContext::new(TargetKind::PlainMarkdown, RegisterMembership::Unregistered)
}

#[cfg(unix)]
fn symlink_or_skip(target: &Path, link: &Path) -> bool {
    match symlink(target, link) {
        Ok(()) => true,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
            ) =>
        {
            false
        }
        Err(error) => panic!("could not create test symlink: {error}"),
    }
}

#[cfg(unix)]
#[test]
fn ignores_external_symlinked_doc_candidates() {
    let vault = temp_vault("symlink-doc");
    let created = imported_doc(&vault, "Symlink doc");
    let id = created.field_str("id").unwrap();
    let source = fs::read_to_string(&created.path).unwrap();
    fs::remove_file(&created.path).unwrap();

    let external_dir = nask_core::test_support::scratch_path(format!(
        "nask-target-external-doc-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&external_dir);
    fs::create_dir_all(&external_dir).unwrap();
    let external_path = external_dir.join("candidate.md");
    fs::write(&external_path, &source).unwrap();

    let escaped_path = vault.docs_dir().join("a-escaped").join("candidate.md");
    let safe_path = vault.docs_dir().join("z-safe").join("candidate.md");
    fs::create_dir_all(escaped_path.parent().unwrap()).unwrap();
    fs::create_dir_all(safe_path.parent().unwrap()).unwrap();
    if !symlink_or_skip(&external_path, &escaped_path) {
        return;
    }
    fs::write(&safe_path, &source).unwrap();

    let target = resolve(&vault, &id).unwrap();
    assert!(matches!(target, Target::ImportedDoc { .. }));
    assert_eq!(target.path(), &fs::canonicalize(safe_path).unwrap());
}

#[cfg(unix)]
#[test]
fn ignores_external_symlinked_issue_candidates() {
    let vault = temp_vault("symlink-issue");
    let created = issue::create_issue(&vault, "Symlink issue", None).unwrap();
    let source_path =
        issue::issue_path_for(&vault, None, created.status, &created.id, &created.slug);
    let source = fs::read_to_string(&source_path).unwrap();
    fs::remove_file(&source_path).unwrap();

    let external_dir = nask_core::test_support::scratch_path(format!(
        "nask-target-external-issue-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&external_dir);
    fs::create_dir_all(&external_dir).unwrap();
    let external_path = external_dir.join(format!("{}.md", created.id));
    fs::write(&external_path, &source).unwrap();

    let escaped_path = vault
        .issues_dir()
        .join("a-escaped")
        .join(format!("{}.md", created.id));
    let safe_path = vault
        .issues_dir()
        .join("z-safe")
        .join(format!("{}.md", created.id));
    fs::create_dir_all(escaped_path.parent().unwrap()).unwrap();
    fs::create_dir_all(safe_path.parent().unwrap()).unwrap();
    if !symlink_or_skip(&external_path, &escaped_path) {
        return;
    }
    fs::write(&safe_path, &source).unwrap();

    let target = resolve(&vault, &created.id).unwrap();
    assert!(matches!(target, Target::LiveIssue { .. }));
    assert_eq!(target.path(), &fs::canonicalize(safe_path).unwrap());
}

#[cfg(unix)]
#[test]
fn ignores_external_symlinked_archive_candidates() {
    let vault = temp_vault("symlink-archive");
    let mut created = issue::create_issue(&vault, "Symlink archive", None).unwrap();
    created.close("done", "2026-08-16T00:00:00Z", true).unwrap();
    issue::write_issue(&vault, &created).unwrap();

    let global_archive = vault.issues_dir().join(".archive").join("closed.jsonl");
    let source = fs::read_to_string(&global_archive).unwrap();
    fs::remove_file(&global_archive).unwrap();

    let external_dir = nask_core::test_support::scratch_path(format!(
        "nask-target-external-archive-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&external_dir);
    fs::create_dir_all(&external_dir).unwrap();
    let external_path = external_dir.join("closed.jsonl");
    fs::write(&external_path, &source).unwrap();
    if !symlink_or_skip(&external_path, &global_archive) {
        return;
    }

    assert!(matches!(
        resolve(&vault, &created.id),
        Err(TargetError::NotFound(_))
    ));
}

#[test]
fn resolves_imported_doc_by_id_stem_and_path() {
    let vault = temp_vault("doc");
    let created = imported_doc(&vault, "Resolver doc");
    let id = created.field_str("id").unwrap();
    let stem = created
        .path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let by_id = resolve(&vault, &id).unwrap();
    assert!(matches!(by_id, Target::ImportedDoc { .. }));
    assert_eq!(by_id.path(), &created.path);

    let by_stem = resolve(&vault, &stem).unwrap();
    assert_eq!(by_stem.path(), &created.path);

    let by_path = resolve(&vault, &format!("docs/knowledge/{stem}.md")).unwrap();
    assert_eq!(by_path.path(), &created.path);
}

/// A vault discovered through a `..`-spelled root resolves doc targets
/// exactly like a canonical root, including the doc reader's round-trip
/// through the stored path the write and delete seams re-address.
#[test]
fn resolves_targets_under_a_dotdot_spelled_root() {
    let vault = temp_vault("dotdot-root");
    let sibling = vault.root.with_file_name(format!(
        "{}-sibling",
        vault.root.file_name().unwrap().to_string_lossy()
    ));
    fs::create_dir_all(&sibling).unwrap();
    let raw = sibling.join("..").join(vault.root.file_name().unwrap());
    let vault = Vault::discover(&raw).unwrap();

    let created = imported_doc(&vault, "Dotdot root doc");
    let id = created.field_str("id").unwrap();
    let stem = created
        .path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // The stored path itself must round-trip (the checked write and
    // delete seams re-read docs by it).
    let reread = doc::read_doc(&vault, &created.path.display().to_string()).unwrap();
    assert_eq!(reread.path, created.path);

    let by_path = resolve(&vault, &format!("docs/knowledge/{stem}.md")).unwrap();
    assert_eq!(by_path.path(), &created.path);

    let by_id = resolve(&vault, &id).unwrap();
    assert_eq!(by_id.path(), &created.path);

    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&sibling).ok();
}

#[test]
fn resolves_live_issue_before_any_archived_record() {
    let vault = temp_vault("live-issue");
    let created = issue::create_issue(&vault, "Live issue", None).unwrap();

    let target = resolve(&vault, &created.id).unwrap();
    assert!(matches!(target, Target::LiveIssue { .. }));
    assert_eq!(target.identifier(), Some(created.id.as_str()));
}

#[test]
fn issue_id_precedes_a_colliding_imported_doc_id() {
    let vault = temp_vault("issue-id-precedence");
    let created = issue::create_issue(&vault, "Shared identity", None).unwrap();
    let doc = imported_doc(&vault, "Other document");
    let text = fs::read_to_string(&doc.path).unwrap();
    let text = nask_core::parse::set_frontmatter_key(
        &text,
        "id",
        serde_yaml::Value::String(created.id.clone()),
    )
    .unwrap();
    fs::write(&doc.path, text).unwrap();

    let target = resolve(&vault, &created.id).unwrap();
    assert!(matches!(target, Target::LiveIssue { .. }));
}

#[test]
fn resolves_closed_issue_as_an_archived_target() {
    let vault = temp_vault("archived-issue");
    let mut created = issue::create_issue(&vault, "Archived issue", None).unwrap();
    created.close("done", "2026-08-16T00:00:00Z", true).unwrap();
    issue::write_issue(&vault, &created).unwrap();

    let target = resolve(&vault, &created.id).unwrap();
    match target {
        Target::ArchivedIssue { id, archive_path } => {
            assert_eq!(id, created.id);
            assert!(archive_path.ends_with(PathBuf::from("closed.jsonl")));
        }
        other => panic!("expected archived issue, got {other:?}"),
    }
}

#[test]
fn searches_closed_archive_when_trash_has_a_different_record() {
    let vault = temp_vault("archive-precedence");
    let mut closed = issue::create_issue(&vault, "Closed issue", None).unwrap();
    closed.close("done", "2026-08-16T00:00:00Z", true).unwrap();
    issue::write_issue(&vault, &closed).unwrap();

    let mut trashed = issue::create_issue(&vault, "Trashed issue", None).unwrap();
    trashed.close("done", "2026-08-16T00:00:01Z", true).unwrap();
    issue::write_issue(&vault, &trashed).unwrap();
    issue::delete_issue(&vault, &trashed.id).unwrap();

    let target = resolve(&vault, &closed.id).unwrap();
    match target {
        Target::ArchivedIssue { archive_path, .. } => {
            assert!(archive_path.ends_with(PathBuf::from("closed.jsonl")));
        }
        other => panic!("expected closed archive target, got {other:?}"),
    }
}

#[test]
fn resolves_unimported_markdown_as_plain_target() {
    let vault = temp_vault("plain");
    fs::create_dir_all(vault.docs_dir().join("plain")).unwrap();
    fs::write(
        vault.docs_dir().join("plain").join("plain-note.md"),
        "# Plain note\n\nThis file is not imported.\n",
    )
    .unwrap();

    let target = resolve(&vault, "docs/plain/plain-note.md").unwrap();
    assert!(matches!(target, Target::PlainMarkdown { .. }));
    assert_eq!(target.kind(), TargetKind::PlainMarkdown);
}

/// The widened classifier (D7, D9): a path the register declares resolves
/// as a doc — `ImportedDoc`, wire `doc` — with the register entry as its
/// identity, so `identifier()` is `None` and the four spellings name the
/// same file. The negative half is the standing constraint's other side:
/// an unregistered root file stays plain and every doc surface refuses it.
/// The pin drives `resolve`, the entry the read paths use, rather than a
/// hand-built target — a kind-keyed resolver fails it.
#[test]
fn a_registered_path_resolves_as_a_doc_without_a_frontmatter_id() {
    let vault = temp_vault("registered-doc-kind");
    fs::write(
        vault.root.join("README.md"),
        "# Readme\n\n## History\n\nProse.\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    for reference in ["./README.md", "README", "README.md"] {
        let target = resolve(&vault, reference).unwrap();
        assert_eq!(
            target.kind(),
            TargetKind::ImportedDoc,
            "`{reference}` is a doc, not plain Markdown ({target:?})"
        );
        assert_eq!(target.identifier(), None, "`{reference}` has no id");
        assert_eq!(
            target.path().file_name().unwrap(),
            "README.md",
            "`{reference}` names the root file"
        );
        assert!(target.protection_context(&vault).is_registered());
        // The doc surface serves it through the same precedence.
        let by_doc = resolve_doc(&vault, reference).unwrap();
        assert_eq!(by_doc.path(), target.path(), "`{reference}` on resolve_doc");
    }

    // A default read serves the authored heading; the register adds no
    // compaction marker.
    let target = resolve(&vault, "README").unwrap();
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let compact = snapshot.read_compact();
    assert!(compact.contains("## History\n\nProse."), "{compact}");
    assert!(!compact.contains("<!-- nask managed:"), "{compact}");

    // The negative pin: an unregistered root file stays plain, and every
    // doc surface refuses it by name.
    fs::write(vault.root.join("NOTES.md"), "# Notes\n\nbody\n").unwrap();
    let plain = resolve(&vault, "./NOTES.md").unwrap();
    assert!(matches!(plain, Target::PlainMarkdown { .. }));
    let error = resolve_doc(&vault, "./NOTES.md").unwrap_err();
    assert!(
        matches!(
            error,
            TargetError::WrongKind {
                found: TargetKind::PlainMarkdown,
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn reports_ambiguity_and_a_doc_surface_refuses_it_too() {
    let vault = temp_vault("ambiguous");
    let imported = imported_doc(&vault, "Shared name");
    let imported_path = vault.docs_dir().join("nested").join("shared-name.md");
    fs::create_dir_all(imported_path.parent().unwrap()).unwrap();
    fs::rename(&imported.path, &imported_path).unwrap();
    let plain_path = vault.docs_dir().join("plain").join("shared-name.md");
    fs::create_dir_all(plain_path.parent().unwrap()).unwrap();
    fs::write(&plain_path, "# Unimported shared name\n").unwrap();

    let error = resolve(&vault, "shared-name").unwrap_err();
    assert!(matches!(error, TargetError::Ambiguous { .. }));

    // A doc-scoped surface resolves through the same order and then
    // filters: it never re-orders the candidates to find a doc among
    // them, so the shared stem stays loud.
    let error = resolve_doc(&vault, "shared-name").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("nested/shared-name.md") && message.contains("plain/shared-name.md"),
        "the ambiguity must name both candidates: {message}"
    );

    // An explicit path is a path: it addresses one file without
    // consulting the stem.
    let by_path = resolve_doc(&vault, "docs/nested/shared-name.md").unwrap();
    assert_eq!(by_path.path(), &imported_path);
}

/// One name, one document: a doc frontmatter id outranks a file stem
/// that happens to spell it, on the shared resolver and on the
/// doc-scoped filter alike.
#[test]
fn a_doc_id_outranks_a_stem_that_spells_it() {
    let vault = temp_vault("doc-id-over-stem");
    let id_owner = imported_doc(&vault, "Id owner");
    let id = id_owner.field_str("id").unwrap();
    let stem_owner = imported_doc(&vault, "Stem owner");
    let renamed = vault.docs_dir().join(format!("{id}.md"));
    fs::rename(&stem_owner.path, &renamed).unwrap();

    let target = resolve(&vault, &id).unwrap();
    assert_eq!(target.path(), &id_owner.path, "the id owns the name");
    let target = resolve_doc(&vault, &id).unwrap();
    assert_eq!(target.path(), &id_owner.path, "the doc surface agrees");

    // The explicit path still addresses the stem owner, which is the
    // documented escape from the collision.
    let by_path = resolve_doc(&vault, &format!("docs/{id}.md")).unwrap();
    assert_eq!(by_path.path(), &renamed);
}

/// Two documents sharing a file stem are a loud ambiguity on the
/// doc-scoped filter, with both candidates named.
#[test]
fn a_doc_surface_reports_duplicate_stems_loudly() {
    let vault = temp_vault("doc-dup-stem");
    let first = imported_doc(&vault, "Alpha note");
    let second = imported_doc(&vault, "Beta note");
    let nested = vault.docs_dir().join("sub");
    fs::create_dir_all(&nested).unwrap();
    let moved = nested.join("alpha-note.md");
    fs::rename(&second.path, &moved).unwrap();
    let stem = first
        .path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_string();

    match resolve_doc(&vault, &stem).unwrap_err() {
        TargetError::Ambiguous { candidates, .. } => {
            assert_eq!(candidates.len(), 2, "both stems must be candidates");
            assert!(
                candidates
                    .iter()
                    .any(|candidate| candidate.path == first.path)
            );
            assert!(candidates.iter().any(|candidate| candidate.path == moved));
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
}

/// A doc stem that spells a live issue id is shadowed on every surface:
/// the shared order ranks the issue first, and the doc-scoped filter
/// refuses it by name instead of returning a different document.
/// A doc surface serves the document a reference legitimately names, even
/// when a live issue claims the same spelling as an id: the doc family
/// decides eligibility *inside* each rank, so a refused candidate cannot
/// deny a valid document. `read` still names the issue, because an id
/// outranks a stem on the kind-agnostic surface.
#[test]
fn a_doc_surface_serves_a_doc_shadowed_by_an_issue_id() {
    let vault = temp_vault("issue-shadows-doc");
    let issue = issue::create_issue(&vault, "Shadowing issue", None).unwrap();
    let doc = imported_doc(&vault, "Shadowed doc");
    let renamed = vault.docs_dir().join(format!("{}.md", issue.id));
    fs::rename(&doc.path, &renamed).unwrap();

    // The kind-agnostic surface names the issue.
    let target = resolve(&vault, &issue.id).unwrap();
    assert!(matches!(target, Target::LiveIssue { .. }));

    // The doc surface names the doc, not a refusal.
    let target = resolve_doc(&vault, &issue.id).unwrap();
    assert_eq!(target.path(), &renamed);
    assert_eq!(target.kind(), TargetKind::ImportedDoc);

    // The document stays reachable by its own id and by path.
    let by_id = resolve_doc(&vault, &doc.field_str("id").unwrap()).unwrap();
    assert_eq!(by_id.path(), &renamed);
    let by_path = resolve_doc(&vault, &format!("docs/{}.md", issue.id)).unwrap();
    assert_eq!(by_path.path(), &renamed);

    // A doc-scoped write lands on the document; the issue is untouched.
    let issue_path = issue::issue_path_for(&vault, None, issue.status, &issue.id, &issue.slug);
    let version = doc::read_doc(&vault, &issue.id).unwrap().version();
    doc::doc_rename_checked(&vault, &issue.id, "shadowed-renamed", &version).unwrap();
    assert!(
        vault
            .docs_dir()
            .join("knowledge/shadowed-renamed.md")
            .is_file()
    );
    assert!(issue_path.is_file(), "the issue must survive a doc rename");

    // A reference that names only an issue is still refused by name.
    let other = issue::create_issue(&vault, "Only an issue", None).unwrap();
    let error = resolve_doc(&vault, &other.id).unwrap_err();
    match &error {
        TargetError::WrongKind { found, .. } => assert_eq!(*found, TargetKind::LiveIssue),
        other => panic!("expected WrongKind, got {other:?}"),
    }
    let message = error.to_string();
    assert!(
        message.contains(&other.id) && message.contains("outside the doc family"),
        "the refusal must name the issue it found: {message}"
    );
}

/// A unique stem and a unique id keep resolving, and an explicit path
/// outranks both on the doc-scoped filter.
#[test]
fn a_doc_surface_keeps_unique_stems_ids_and_paths_working() {
    let vault = temp_vault("doc-unique");
    let created = imported_doc(&vault, "Unique note");
    let id = created.field_str("id").unwrap();
    let stem = created
        .path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_string();

    for form in [id, stem.clone(), format!("docs/knowledge/{stem}.md")] {
        let target = resolve_doc(&vault, &form).unwrap();
        assert_eq!(target.path(), &created.path, "form {form:?}");
    }

    // A Markdown file outside the docs tree is not a doc: the plain
    // target is refused by name rather than served by a doc surface.
    let root_markdown = vault.root.join("notes.md");
    fs::write(&root_markdown, "# Notes\n\nbody\n").unwrap();
    let error = resolve_doc(&vault, "./notes.md").unwrap_err();
    assert!(
        matches!(
            error,
            TargetError::WrongKind {
                found: TargetKind::PlainMarkdown,
                ..
            }
        ),
        "expected a wrong-kind refusal, got {error:?}"
    );
}

/// A nask document that fails schema validation is still a document. It
/// keeps both of its addresses — the frontmatter id and the file stem —
/// and resolves as the doc family; conformance governs what an operation
/// may do, never whether the document can be found. A foreign file with
/// no `type` never claims an id address, so an `id:` borrowed from
/// another tool cannot shadow a real document.
#[test]
fn a_schema_invalid_doc_keeps_both_its_id_and_stem_addresses() {
    let vault = temp_vault("doc-schema-invalid");
    let path = vault
        .docs_dir()
        .join("research")
        .join("projects")
        .join("no-cat-note.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "---\nid: NASK-fm0600\ntype: research-note\ntitle: No Cat Note\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         ## No Cat Note\n\nbody\n",
    )
    .unwrap();

    for form in [
        "NASK-fm0600",
        "no-cat-note",
        "docs/research/projects/no-cat-note.md",
    ] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &path, "form {form:?}");
        assert_eq!(target.kind(), TargetKind::ImportedDoc, "form {form:?}");
        assert_eq!(target.identifier(), Some("NASK-fm0600"), "form {form:?}");
    }

    // Addressable, not conformant: the operation still refuses for the
    // precise schema reason rather than a generic not-found.
    let error = doc::doc_category(&vault, "NASK-fm0600").unwrap_err();
    assert!(
        matches!(
            error,
            doc::DocError::Schema(SchemaError::MissingMandatory(ref field)) if field == "category"
        ),
        "expected the absent-category schema error, got {error:?}"
    );

    // A foreign file that happens to carry an `id` but no nask `type`
    // keeps its path and stem addresses only.
    let foreign = vault.docs_dir().join("vendor").join("widget.md");
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(
        &foreign,
        "---\nid: WIDGET-1\ntitle: Widget\n---\n\n# Widget\n\nbody\n",
    )
    .unwrap();
    let target = resolve_doc(&vault, "WIDGET-1");
    assert!(
        matches!(target, Err(TargetError::NotFound(_))),
        "a foreign id must not claim a nask address: {target:?}"
    );
    assert_eq!(
        resolve_doc(&vault, "widget").unwrap().kind(),
        TargetKind::PlainMarkdown
    );
}

/// The id address belongs to declared doc types only. A foreign Markdown
/// file that merely declares a `type:` (Hugo posts, Jekyll pages) must
/// not claim an id address, or it would outrank — and silently shadow —
/// a real document's stem on every doc surface.
#[test]
fn a_foreign_type_id_never_shadows_a_document_stem() {
    let vault = temp_vault("foreign-type-id");
    let real = imported_doc(&vault, "Alpha Note");
    let foreign = vault.docs_dir().join("vendor").join("widget.md");
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(
        &foreign,
        "---\ntype: post\nid: alpha-note\ntitle: Planted Widget\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Planted Widget\n\nbody\n",
    )
    .unwrap();

    // The stem still names the real document in every spelling.
    for form in [
        "alpha-note",
        "docs/knowledge/alpha-note.md",
        "docs/knowledge/alpha-note",
    ] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &real.path, "form {form:?}");
        assert_eq!(target.kind(), TargetKind::ImportedDoc, "form {form:?}");
    }

    // The planted file keeps its own stem address, as plain Markdown.
    let planted = resolve_doc(&vault, "widget").unwrap();
    assert_eq!(planted.path(), &foreign);
    assert_eq!(planted.kind(), TargetKind::PlainMarkdown);

    // A doc-scoped write lands on the real document, never the planted
    // file.
    let version = doc::read_doc(&vault, "alpha-note").unwrap().version();
    doc::doc_rename_checked(&vault, "alpha-note", "renamed", &version).unwrap();
    assert!(
        vault.docs_dir().join("knowledge/renamed.md").is_file(),
        "the real document is the rename target"
    );
    assert!(
        foreign.is_file(),
        "the planted file must never be the rename target"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The id contract has two halves, and they are independent. A slug-shaped
/// id never becomes an address, so a planted file cannot borrow another
/// document's stem as its id and win that name — but the declared type
/// still makes it a document, so the kind-gated views serve it by its own
/// stem rather than calling one file two kinds.
#[test]
fn a_slug_shaped_id_never_claims_a_document_address() {
    let vault = temp_vault("slug-shaped-id");
    let real = imported_doc(&vault, "Alpha Note");
    let foreign = vault.docs_dir().join("vendor-widget.md");
    fs::write(
        &foreign,
        "---\ntype: doc\nid: alpha-note\ntitle: Planted Widget\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Planted Widget\n\nbody\n",
    )
    .unwrap();

    // The stem names the real document; the borrowed id is not an address.
    for form in [
        "alpha-note",
        "docs/knowledge/alpha-note.md",
        "docs/knowledge/alpha-note",
    ] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &real.path, "form {form:?}");
    }
    let planted = resolve_doc(&vault, "vendor-widget").unwrap();
    assert_eq!(planted.path(), &foreign);
    assert_eq!(
        planted.kind(),
        TargetKind::ImportedDoc,
        "a declared type is a doc kind even when its id is not an address"
    );
    assert!(
        matches!(resolve_doc(&vault, "alpha-note").map(|t| t.path().to_path_buf()), Ok(path) if path == real.path),
        "the borrowed id must never address the planted file"
    );

    // A destructive doc operation on the stem acts on the real document.
    let version = doc::read_doc(&vault, "alpha-note").unwrap().version();
    doc::doc_rename_checked(&vault, "alpha-note", "renamed", &version).unwrap();
    assert!(vault.docs_dir().join("knowledge/renamed.md").is_file());
    assert!(
        foreign.is_file(),
        "the planted file must never be the rename target"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A type that is a near miss of a declared name is foreign: it keeps its
/// path and stem addresses, never an id one.
#[test]
fn a_near_miss_type_keeps_no_id_address() {
    let vault = temp_vault("near-miss-type");
    let path = vault.docs_dir().join("near-miss.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        &path,
        "---\ntype: documents\nid: NASK-nmr001\ntitle: Near Miss\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Near Miss\n\nbody\n",
    )
    .unwrap();

    assert!(matches!(
        resolve_doc(&vault, "NASK-nmr001"),
        Err(TargetError::NotFound(_))
    ));
    assert_eq!(
        resolve_doc(&vault, "near-miss").unwrap().kind(),
        TargetKind::PlainMarkdown
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The criterion is the effective schema, not the built-ins: a type the
/// vault declares in `doc_types:` keeps its id address.
#[test]
fn a_custom_declared_type_keeps_its_id_address() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-target-custom-type-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let _seeded = Vault::init(&dir, "NASK").unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  widget:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let path = vault.docs_dir().join("custom.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        &path,
        "---\ntype: widget\nid: NASK-wdg001\ntitle: Custom\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Custom\n\nbody\n",
    )
    .unwrap();

    for form in ["NASK-wdg001", "custom"] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &path, "form {form:?}");
        assert_eq!(target.kind(), TargetKind::ImportedDoc, "form {form:?}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// Two files claiming one vault-shaped id are a loud ambiguity, never a
/// silent first-in-path-order win — least of all for a destructive
/// operation.
#[test]
fn duplicate_valid_ids_are_a_loud_ambiguity() {
    let vault = temp_vault("duplicate-valid-id");
    let first = imported_doc(&vault, "First");
    let id = first.field_str("id").unwrap();
    let second = vault.docs_dir().join("second.md");
    fs::write(
        &second,
        format!(
            "---\nid: {id}\ntype: doc\ntitle: Second\n\
             created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
             # Second\n\nbody\n"
        ),
    )
    .unwrap();

    let error = resolve_doc(&vault, &id).unwrap_err();
    match &error {
        TargetError::Ambiguous { candidates, .. } => {
            assert_eq!(candidates.len(), 2, "both claimants are named: {error:?}");
        }
        other => panic!("expected a loud ambiguity, got {other:?}"),
    }
    assert!(
        doc::delete_doc(&vault, &id).is_err(),
        "a destructive surface must not pick one claimant"
    );
    assert!(first.path.is_file() && second.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

/// A path is a path (D9 rule 1): the `./` form names the vault-root file
/// and nothing else, while the docs-tree document keeps the bare name. One
/// spelling never names two files, so the doc surface refuses the root
/// file by name instead of silently serving the docs document.
#[test]
fn the_dot_form_names_the_root_file_and_the_bare_name_the_doc() {
    let vault = temp_vault("root-readme");
    let doc = imported_doc(&vault, "Readme");
    let root_file = vault.root.join("readme.md");
    fs::write(&root_file, "# Root\n").unwrap();

    // The explicit path is the root file on the kind-agnostic surface, and
    // the doc surface refuses it by name rather than answering the docs
    // document under the same spelling.
    let target = resolve(&vault, "./readme.md").unwrap();
    assert_eq!(target.path(), &root_file);
    let error = resolve_doc(&vault, "./readme.md").unwrap_err();
    assert!(
        matches!(
            error,
            TargetError::WrongKind {
                found: TargetKind::PlainMarkdown,
                ..
            }
        ),
        "the doc surface names the plain root target: {error}"
    );

    // The bare name is the docs-tree document, with or without its suffix.
    for form in ["readme", "readme.md"] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &doc.path, "form {form:?}");
    }
    // `./<stem>` is a path, not a docs-relative name: no such root file.
    assert!(matches!(
        resolve(&vault, "./readme"),
        Err(TargetError::NotFound(_))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

/// An out-of-tree file reached through a `docs/` symlink may carry a
/// vault-shaped id, but that id must not deny a real document its stem on
/// a doc surface. `read` keeps the out-of-tree id (read-only, and a
/// collision would be a loud ambiguity).
#[cfg(unix)]
#[test]
fn an_out_of_tree_id_does_not_deny_a_doc_stem() {
    let vault = temp_vault("out-of-tree-id");
    let real = imported_doc(&vault, "Real Note");
    // The real document's STEM is what the out-of-tree id spells: the
    // id rank must not let an ineligible candidate deny it.
    let renamed = vault.docs_dir().join("NASK-out001.md");
    fs::rename(&real.path, &renamed).unwrap();
    let outside = vault.root.join("notes").join("outside.md");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(
        &outside,
        "---\nid: NASK-out001\ntype: doc\ntitle: Outside Claim\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Outside Claim\n\nbody\n",
    )
    .unwrap();
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let link = vault.docs_dir().join("linked.md");
    if !symlink_or_skip(&outside, &link) {
        return;
    }

    let target = resolve_doc(&vault, "NASK-out001").unwrap();
    assert_eq!(target.path(), &renamed);

    let any = resolve(&vault, "NASK-out001").unwrap();
    assert_eq!(any.kind(), TargetKind::ImportedDoc);
    assert_eq!(any.path(), &outside);
    fs::remove_dir_all(&vault.root).ok();
}

/// An unreadable document must not become an unaddressable one without
/// anyone noticing: its id lookup reports the real failure.
#[cfg(unix)]
#[test]
fn an_unreadable_document_keeps_its_id_address_loud() {
    let vault = temp_vault("unreadable-id");
    let created = imported_doc(&vault, "Secret");
    let id = created.field_str("id").unwrap();
    let original = fs::metadata(&created.path).unwrap().permissions();
    let mut denied = original.clone();
    denied.set_mode(0o000);
    fs::set_permissions(&created.path, denied).unwrap();
    // Running as root can read anyway: the scenario needs the denial.
    if fs::read_to_string(&created.path).is_ok() {
        fs::set_permissions(&created.path, original).unwrap();
        fs::remove_dir_all(&vault.root).ok();
        return;
    }

    let error = resolve_doc(&vault, &id).unwrap_err();
    assert!(
        !matches!(error, TargetError::NotFound(_)),
        "the id address must not vanish silently: {error:?}"
    );

    fs::set_permissions(&created.path, original).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

/// A symlink under `docs/` that canonically points outside the docs tree
/// is not a doc target. A doc surface must refuse it rather than rename,
/// move or trash the file it names — an issue file most of all.
#[cfg(unix)]
#[test]
fn a_doc_symlink_escaping_the_docs_tree_is_not_a_doc_target() {
    let vault = temp_vault("docs-escape");
    let issue = issue::create_issue(&vault, "Sym Issue", None).unwrap();
    let issue_path = issue::issue_path_for(&vault, None, issue.status, &issue.id, &issue.slug);
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let link = vault.docs_dir().join("linked.md");
    if !symlink_or_skip(&issue_path, &link) {
        return;
    }

    let error = resolve_doc(&vault, "docs/linked.md").unwrap_err();
    assert!(
        matches!(error, TargetError::WrongKind { .. }),
        "expected a wrong-kind refusal, got {error:?}"
    );
    let error = doc::delete_doc(&vault, "docs/linked.md").unwrap_err();
    assert!(
        matches!(error, doc::DocError::Resolve(TargetError::WrongKind { .. })),
        "expected a resolution refusal, got {error:?}"
    );
    assert!(
        issue_path.is_file(),
        "an issue file must survive a doc-surface delete"
    );
    fs::remove_file(&link).unwrap();

    // The same containment holds for a nask-shaped document kept outside
    // the docs tree and reachable only through a docs symlink.
    let outside = vault.root.join("notes").join("outside.md");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(
        &outside,
        "---\nid: NASK-out001\ntype: doc\ntitle: Outside\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Outside\n\nbody\n",
    )
    .unwrap();
    let link = vault.docs_dir().join("linked2.md");
    if !symlink_or_skip(&outside, &link) {
        return;
    }
    for form in ["outside", "docs/linked2.md"] {
        let error = resolve_doc(&vault, form).unwrap_err();
        assert!(
            matches!(error, TargetError::WrongKind { .. }),
            "form {form:?}: expected a wrong-kind refusal, got {error:?}"
        );
    }
    // The symlink's own name is not an address: the index keys on the
    // canonical path, whose stem is `outside`.
    assert!(matches!(
        resolve_doc(&vault, "linked2"),
        Err(TargetError::NotFound(_))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

/// The docs tree's suffix-less address stays: `docs/<stem>` and the bare
/// stem resolve the document. A `./` path is a vault-root path and does
/// not fall through to the docs tree — the reference names no file.
#[test]
fn docs_root_stem_forms_resolve_and_dot_paths_do_not_fall_through() {
    let vault = temp_vault("extensionless-docs-root");
    let created = imported_doc(&vault, "Hello World");

    for form in [
        "hello-world",
        "docs/knowledge/hello-world",
        "docs/knowledge/hello-world.md",
    ] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &created.path, "form {form:?}");
    }
    for form in ["./hello-world", "./hello-world.md"] {
        assert!(
            matches!(resolve_doc(&vault, form), Err(TargetError::NotFound(_))),
            "form {form:?} is a path, not a docs-relative name"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The same spelling under a configured `paths.docs` root resolves too.
#[test]
fn extension_less_configured_docs_root_stem_resolves() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-target-custom-root-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let _seeded = Vault::init(&dir, "NASK").unwrap();
    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let created = imported_doc(&vault, "Cust Note");

    for form in [
        "notes/knowledge/cust-note",
        "cust-note",
        "notes/knowledge/cust-note.md",
    ] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.path(), &created.path, "form {form:?}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// `issue show` (via `issue::find_issue_path`) resolves a full slug-based
/// filename stem (`<ID>-<slug>`), and the unified read surface
/// (`target::resolve`, shared by `issue read` and `nask read`) must accept
/// the same form: an exact-stem candidate whose frontmatter `id` differs
/// from the needle is legitimate, and both addressing forms fail to
/// diverge — they resolve to the same `LiveIssue` target.
#[test]
fn resolves_live_issue_by_full_slug_stem_like_show() {
    let vault = temp_vault("slug-stem");
    let created = issue::create_issue(&vault, "Probe issue alpha", None).unwrap();
    let id = created.id.clone();
    let expected = issue::issue_path_for(&vault, None, created.status, &created.id, &created.slug);

    let full_stem = expected
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap()
        .to_string();
    assert!(
        full_stem.len() > id.len(),
        "slug form must differ from bare id"
    );

    // Bare id resolves on both surfaces.
    let by_id = resolve(&vault, &id).unwrap();
    assert_eq!(by_id.path(), &expected);

    // Full slug stem (`<ID>-<slug>`) resolves via `issue show`'s resolver.
    assert_eq!(
        issue::find_issue_path(&vault, &full_stem).unwrap(),
        expected,
        "issue show accepts the full slug stem"
    );

    // The unified read surface must resolve the same stem form.
    let by_stem = resolve(&vault, &full_stem).unwrap();
    assert!(
        matches!(by_stem, Target::LiveIssue { .. }),
        "unified resolve must accept the full slug stem"
    );
    assert_eq!(by_stem.path(), &expected);

    // A suffix makes the spelling a file name (D9 rule 2): an id never
    // carries one, so the suffixed slug is not an issue address. `show`
    // keeps its own stem matcher; the unified read surface reserves the
    // suffixed spelling for a file, and no file here carries that stem.
    let with_ext = format!("{full_stem}.md");
    assert_eq!(
        issue::find_issue_path(&vault, &with_ext).unwrap(),
        expected,
        "show accepts this form as well"
    );
    assert!(
        matches!(resolve(&vault, &with_ext), Err(TargetError::NotFound(_))),
        "a suffixed slug is a file spelling, and no file carries it"
    );
}

#[test]
fn rejects_not_found_and_unsafe_paths() {
    let vault = temp_vault("errors");
    let outside = nask_core::test_support::scratch_path(format!(
        "nask-target-outside-does-not-exist-{}.md",
        std::process::id()
    ));

    assert!(matches!(
        resolve(&vault, "missing-target"),
        Err(TargetError::NotFound(_))
    ));
    assert!(matches!(
        resolve(&vault, &outside.display().to_string()),
        Err(TargetError::InvalidPath(_))
    ));
    assert!(matches!(
        resolve(&vault, "../outside.md"),
        Err(TargetError::InvalidPath(_))
    ));
}

#[test]
fn classifies_managed_and_custom_fields_without_namespace_migration() {
    assert_eq!(
        classify_field(TargetKind::PlainMarkdown, "id"),
        FieldClass::Custom
    );
    assert_eq!(
        classify_field(TargetKind::ImportedDoc, "id"),
        FieldClass::Identity
    );
    assert_eq!(
        classify_field(TargetKind::ImportedDoc, "updated"),
        FieldClass::Auto
    );
    assert_eq!(
        classify_field(TargetKind::ImportedDoc, "title"),
        FieldClass::DocSchemaTemplate
    );
    assert_eq!(
        classify_field(TargetKind::LiveIssue, "status"),
        FieldClass::IssueWorkflow
    );
    assert_eq!(
        classify_field(TargetKind::LiveIssue, "priority"),
        FieldClass::IssueWorkflow
    );
    assert_eq!(
        classify_field(TargetKind::LiveIssue, "owner"),
        FieldClass::Custom
    );
    assert_eq!(
        classify_field(TargetKind::LiveIssue, "params.owner"),
        FieldClass::Custom
    );
    assert_eq!(
        classify_field(TargetKind::ImportedDoc, "custom.owner"),
        FieldClass::Custom
    );
}

#[test]
fn classifies_managed_sections_and_protected_ranges() {
    assert_eq!(
        classify_section(doc_context(), "History"),
        Some(ManagedSection::History)
    );
    assert_eq!(
        classify_section(doc_context(), "Related"),
        Some(ManagedSection::Related)
    );
    assert_eq!(
        classify_section(issue_context(), "Subtasks"),
        Some(ManagedSection::Subtasks)
    );
    assert_eq!(classify_section(plain_context(), "History"), None);

    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Related\n\n- [[other]]\n\n## History\n\n- created\n\n## Comments\n\n```yaml\n[]\n```\n";
    let ranges = protected_ranges(text, doc_context()).unwrap();
    assert!(
        ranges
            .iter()
            .any(|range| range.kind == ProtectedRangeKind::FrontmatterFence)
    );
    let owner_start = text.find("owner: alice").unwrap();
    let owner_end = owner_start + "owner: alice\n".len();
    assert!(
        !ranges
            .iter()
            .any(|range| range.overlaps(owner_start, owner_end))
    );
    for section in [
        ManagedSection::Related,
        ManagedSection::History,
        ManagedSection::Comments,
    ] {
        assert!(ranges.iter().any(|range| {
            range.kind == ProtectedRangeKind::Section(section) && range.start < range.end
        }));
    }

    let issue_text = "---\nid: NASK-aaaaaa\ntitle: Issue\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n  - one\ncreated_at: now\nupdated_at: now\n---\n\n## Description\n\nBody.\n";
    let issue_ranges = protected_ranges(issue_text, issue_context()).unwrap();
    let label_start = issue_text.find("labels:").unwrap();
    let label_value_start = issue_text.find("  - one").unwrap();
    assert!(issue_ranges.iter().any(|range| {
        range.kind == ProtectedRangeKind::FrontmatterField("labels".to_string())
            && range.start == label_start
            && range.overlaps(label_value_start, label_value_start + "  - one\n".len())
    }));
}

/// The acceptance for the target-aware protection context: the set is a
/// property of the target's kind **and** its register membership, not of
/// the kind alone. A registered target classifies none of the four managed
/// section names and resolves no protected range or managed span — its
/// frontmatter fence and field ranges included — while the docs-tree doc
/// and the live issue keep their sets. A kind-keyed context fails here.
#[test]
fn protection_context_is_keyed_on_kind_and_register_membership() {
    let body = "# Example\n\n## Body\n\ncontent\n\n## History\n\n- created\n\n## Comments\n\n### comment-c1\n\nquestion\n\n## Related\n\n- [[other]]\n\n## Subtasks\n\n- [ ] one\n";
    let text = format!(
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\n---\n\n{body}"
    );

    let registered =
        ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Registered);
    assert_eq!(registered.kind(), TargetKind::ImportedDoc);
    assert!(registered.is_registered());
    assert!(!registered.owns_managed_sections());
    for title in ["History", "Comments", "Related", "Subtasks"] {
        assert_eq!(
            classify_section(registered, title),
            None,
            "`## {title}` is repository-authored content on a registered target"
        );
    }
    // The folded managed-block loop protects every folded block regardless
    // of any heading, so the context must gate it too.
    let folded_body = "<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- created\n</details>\n\n## Body\n\ncontent\n";
    assert!(
        protected_ranges(folded_body, registered)
            .unwrap()
            .is_empty(),
        "a registered target's folded block is repository-authored content"
    );
    assert!(
        nask_core::fold::managed_section_spans(folded_body, registered).is_empty(),
        "a registered target owns no folded span"
    );

    assert!(
        protected_ranges(&text, registered).unwrap().is_empty(),
        "a registered target has no protected range, not even its frontmatter"
    );
    assert!(
        nask_core::fold::managed_section_spans(body, registered).is_empty(),
        "a registered target owns no managed span"
    );

    // Register membership applies to every kind, not to docs alone: the
    // kind keeps its own section set while unregistered and loses it when
    // the same kind is registered.
    let issue = ProtectionContext::new(TargetKind::LiveIssue, RegisterMembership::Unregistered);
    for (title, section) in [
        ("History", ManagedSection::History),
        ("Comments", ManagedSection::Comments),
        ("Related", ManagedSection::Related),
        ("Subtasks", ManagedSection::Subtasks),
    ] {
        assert_eq!(classify_section(issue, title), Some(section));
    }
    assert!(
        !protected_ranges(&text, issue).unwrap().is_empty(),
        "the live-issue context keeps its ranges"
    );
    let registered_issue =
        ProtectionContext::new(TargetKind::LiveIssue, RegisterMembership::Registered);
    for title in ["History", "Comments", "Related", "Subtasks"] {
        assert_eq!(classify_section(registered_issue, title), None);
    }

    let docs_tree =
        ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Unregistered);
    for (title, section) in [
        ("History", ManagedSection::History),
        ("Comments", ManagedSection::Comments),
        ("Related", ManagedSection::Related),
    ] {
        assert_eq!(classify_section(docs_tree, title), Some(section));
    }
    assert_eq!(classify_section(docs_tree, "Subtasks"), None);
    let docs_ranges = protected_ranges(&text, docs_tree).unwrap();
    assert!(
        docs_ranges
            .iter()
            .any(|range| range.kind == ProtectedRangeKind::FrontmatterFence),
        "the docs-tree context keeps its frontmatter fence"
    );
    for section in [
        ManagedSection::History,
        ManagedSection::Comments,
        ManagedSection::Related,
    ] {
        assert!(
            docs_ranges
                .iter()
                .any(|range| range.kind == ProtectedRangeKind::Section(section)),
            "the docs-tree context keeps {section:?}"
        );
    }
    assert!(
        !nask_core::fold::managed_section_spans(body, docs_tree).is_empty(),
        "the docs-tree context keeps its spans"
    );
    assert!(
        protected_ranges(folded_body, docs_tree)
            .unwrap()
            .iter()
            .any(|range| range.kind == ProtectedRangeKind::Section(ManagedSection::History)),
        "the docs-tree context keeps the folded managed block"
    );
}

/// The context reads register membership: a path the register declares is
/// a member whatever the target currently classifies as.
#[test]
fn register_membership_enters_the_protection_context() {
    let vault = temp_vault("protection-context");
    fs::create_dir_all(vault.root.join(".github")).unwrap();
    fs::write(
        vault.root.join("README.md"),
        "# Readme\n\n## History\n\nProse.\n",
    )
    .unwrap();
    fs::write(
        vault.root.join(".github/PULL_REQUEST_TEMPLATE.md"),
        "# Template\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!(
            "{config}managed_paths:\n  README.md: raw\n  .github/PULL_REQUEST_TEMPLATE.md: raw\n"
        ),
    )
    .unwrap();

    let root_file = Target::PlainMarkdown {
        path: vault.root.join("README.md"),
    };
    let context = root_file.protection_context(&vault);
    assert_eq!(context.kind(), TargetKind::PlainMarkdown);
    assert!(context.is_registered());

    let nested = Target::PlainMarkdown {
        path: vault.root.join(".github/PULL_REQUEST_TEMPLATE.md"),
    };
    assert!(nested.protection_context(&vault).is_registered());

    let unregistered = Target::PlainMarkdown {
        path: vault.root.join("NOTES.md"),
    };
    let context = unregistered.protection_context(&vault);
    assert!(!context.is_registered());
    assert_eq!(context.register(), RegisterMembership::Unregistered);

    // The key lookup uses the loader's comparison form, so a path spelled
    // through a component that does not exist still folds to its key.
    let spelled = Target::PlainMarkdown {
        path: vault.root.join("absent/../README.md"),
    };
    assert!(
        spelled.protection_context(&vault).is_registered(),
        "the comparison form folds `..` before the key lookup"
    );
}

#[test]
fn protects_quoted_managed_keys_and_multiline_values() {
    let text = "---\n\"id\": NASK-aaaaaa\n'status': open\n\"priority\": 2\n'labels':\n  - one\n  - two\n---\n\n# Issue\n";
    let ranges = protected_ranges(text, issue_context()).unwrap();

    for (spelling, normalized) in [
        ("\"id\"", "id"),
        ("'status'", "status"),
        ("\"priority\"", "priority"),
        ("'labels'", "labels"),
    ] {
        let start = text.find(spelling).unwrap();
        assert!(ranges.iter().any(|range| {
            range.kind == ProtectedRangeKind::FrontmatterField(normalized.to_string())
                && range.start == start
        }));
    }

    let labels_value_start = text.find("  - one").unwrap();
    assert!(ranges.iter().any(|range| {
        range.kind == ProtectedRangeKind::FrontmatterField("labels".to_string())
            && range.overlaps(labels_value_start, labels_value_start + "  - one\n".len())
    }));
}

/// A registered document has no frontmatter fields, so the field
/// classifier must not refine a name against the doc schema for it: the
/// answer is the static kind classification. The same name on a
/// docs-tree document is schema-declared, so the pin is not passing
/// because the schema cannot see the field.
#[test]
fn a_registered_target_is_never_asked_for_field_classes() {
    let vault = temp_vault("registered-field-classes");
    fs::write(vault.root.join("README.md"), "# Readme\n\nBody prose.\n").unwrap();
    let created = imported_doc(&vault, "Effective schema");
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!(
            "{config}doc_types:\n  doc:\n    fields:\n      owner:\n        kind: mandatory\n\
             managed_paths:\n  README.md: raw\n"
        ),
    )
    .unwrap();

    let registered = Target::ImportedDoc {
        path: vault.root.join("README.md"),
        id: None,
    };
    assert_eq!(
        classify_field_for(&vault, &registered, "owner").unwrap(),
        FieldClass::Custom,
        "a registered file carries no fields to classify against the doc schema"
    );

    let docs_target = resolve(&vault, created.field_str("id").unwrap().as_str()).unwrap();
    assert_eq!(
        classify_field_for(&vault, &docs_target, "owner").unwrap(),
        FieldClass::DocSchemaTemplate,
        "the same name on a docs-tree document is schema-declared"
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn classifies_effective_custom_doc_fields_as_custom() {
    let vault = temp_vault("effective-custom-field");
    let created = imported_doc(&vault, "Effective schema");
    let text = fs::read_to_string(&created.path).unwrap();
    let text = nask_core::parse::set_frontmatter_key(
        &text,
        "custom_field",
        serde_yaml::Value::String("editable".to_string()),
    )
    .unwrap();
    fs::write(&created.path, &text).unwrap();

    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      custom_field:\n        kind: custom\n      optional_field:\n        kind: optional\n",
    )
    .unwrap();

    let target = resolve(&vault, created.field_str("id").unwrap().as_str()).unwrap();
    assert_eq!(
        classify_field_for(&vault, &target, "custom_field").unwrap(),
        FieldClass::Custom
    );
    assert_eq!(
        classify_field_for(&vault, &target, "optional_field").unwrap(),
        FieldClass::DocSchemaTemplate
    );

    let ranges = protected_ranges_for(&vault, &target, &text).unwrap();
    let custom_start = text.find("custom_field:").unwrap();
    assert!(!ranges.iter().any(|range| {
        range.kind == ProtectedRangeKind::FrontmatterField("custom_field".to_string())
            && range.overlaps(
                custom_start,
                custom_start + "custom_field: editable\n".len(),
            )
    }));
}

// ---------------------------------------------------------------------------
// Verbatim-path normalization — `\\?\` (disk) and `\\?\UNC\` (UNC)
// prefixes must never make a containment `starts_with` silently false.
// The strip is string-level and platform-independent, so the logic tests
// run on unix with synthetic verbatim input; the genuinely Windows-only
// canonicalize round-trip is `#[cfg(windows)]` and ready for a Windows
// CI runner.
// ---------------------------------------------------------------------------

use nask_core::target::normalize_verbatim;

#[test]
fn normalize_verbatim_strips_disk_prefix() {
    let verbatim = Path::new(r"\\?\C:\vault\docs\note.md");
    assert_eq!(
        normalize_verbatim(verbatim),
        PathBuf::from(r"C:\vault\docs\note.md"),
    );
}

#[test]
fn normalize_verbatim_strips_unc_prefix() {
    let verbatim = Path::new(r"\\?\UNC\server\share\vault\note.md");
    assert_eq!(
        normalize_verbatim(verbatim),
        PathBuf::from(r"\\server\share\vault\note.md"),
    );
}

#[test]
fn normalize_verbatim_keeps_plain_paths() {
    // Plain Windows forms pass through.
    assert_eq!(
        normalize_verbatim(Path::new(r"C:\vault\note.md")),
        PathBuf::from(r"C:\vault\note.md"),
    );
    assert_eq!(
        normalize_verbatim(Path::new(r"\\server\share\note.md")),
        PathBuf::from(r"\\server\share\note.md"),
    );
    // Real unix paths (and relative paths) pass through unchanged.
    assert_eq!(
        normalize_verbatim(Path::new("/tmp/vault/docs/note.md")),
        PathBuf::from("/tmp/vault/docs/note.md"),
    );
    assert_eq!(
        normalize_verbatim(Path::new("docs/note.md")),
        PathBuf::from("docs/note.md"),
    );
}

#[test]
fn normalize_verbatim_is_idempotent() {
    let verbatim = Path::new(r"\\?\C:\vault\note.md");
    let once = normalize_verbatim(verbatim);
    assert_eq!(normalize_verbatim(&once), once);
}

#[test]
fn verbatim_and_plain_forms_normalize_to_one_shared_form() {
    // The broken containment shape: one side verbatim (what
    // `fs::canonicalize` returns on Windows), the other plain —
    // `starts_with` silently fails between the two forms. The fix's
    // core property is FORM UNIFICATION: both spellings of the same
    // location normalize to one shared form, so a containment
    // comparison between them cannot silently diverge. (Path component
    // parsing itself is platform-native — the real `starts_with`
    // containment round-trip is pinned in the `#[cfg(windows)]` test
    // below for a Windows runner.)
    let plain_root = Path::new(r"C:\vault");
    assert_eq!(normalize_verbatim(Path::new(r"\\?\C:\vault")), plain_root,);
    let plain_target = Path::new(r"C:\vault\docs\note.md");
    assert_eq!(
        normalize_verbatim(Path::new(r"\\?\C:\vault\docs\note.md")),
        plain_target,
    );
    // The outside-vault location normalizes to ITS plain form, which is
    // not the vault form — no normalization can fold outside in.
    assert_ne!(
        normalize_verbatim(Path::new(r"\\?\C:\elsewhere\note.md")),
        plain_target,
    );
}

#[test]
#[cfg(windows)]
fn verbatim_containment_starts_with_holds_on_windows() {
    // The real containment decision after normalization — `starts_with`
    // over component parsing.
    let root = normalize_verbatim(Path::new(r"\\?\C:\vault"));
    let target = normalize_verbatim(Path::new(r"\\?\C:\vault\docs\note.md"));
    assert!(
        target.starts_with(root),
        "containment must hold: {target:?}"
    );
    let outside = normalize_verbatim(Path::new(r"\\?\C:\elsewhere\note.md"));
    assert!(
        !outside.starts_with(root),
        "outside paths must stay rejected: {outside:?}"
    );
}

#[test]
#[cfg(windows)]
fn canonicalize_produces_verbatim_paths_containment_still_holds() {
    // The real canonicalize round-trip: `fs::canonicalize` yields a
    // `\\?\`-prefixed path on Windows; the containment comparison must
    // survive it.
    let base =
        nask_core::test_support::scratch_path(format!("nask-verbatim-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let canonical = fs::canonicalize(&base).unwrap();
    let normalized = normalize_verbatim(&canonical);
    assert!(
        normalized.starts_with(normalize_verbatim(
            &fs::canonicalize(std::env::temp_dir()).unwrap()
        )),
        "a verbatim-canonicalized path must stay contained: {normalized:?}"
    );
    fs::remove_dir_all(&base).ok();
}

#[test]
fn containment_rejects_external_paths_without_symlink_creation() {
    // The cross-platform half of the symlink containment suite: the
    // escape-rejection property holds without any symlink creation — an
    // absolute path that canonicalizes outside the vault is rejected
    // wherever canonicalize works (unix, macOS, and Windows where
    // junctions resolve too). This test runs on every platform; the
    // symlink-creation variants above stay `#[cfg(unix)]`.
    let vault = temp_vault("containment-no-symlink");
    let external_dir =
        nask_core::test_support::scratch_path(format!("nask-target-ext-ns-{}", std::process::id()));
    let _ = fs::remove_dir_all(&external_dir);
    fs::create_dir_all(&external_dir).unwrap();
    let external_file = external_dir.join("outside.md");
    fs::write(&external_file, "---\ntitle: outside\n---\n\nbody\n").unwrap();

    let result = resolve(&vault, &external_file.display().to_string());
    assert!(
        matches!(&result, Err(TargetError::InvalidPath(_))),
        "an external absolute path must be rejected: {result:?}"
    );
    fs::remove_dir_all(&external_dir).ok();
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// A BARE Comments span is protected through its whole span (the shared v2
// span end), exactly as the fold and codeblock seams read it: a legal
// level-1/2 heading line in a comment body closes the heading-tree section
// range but never the section, so the tree range would leave the
// post-heading span lines unprotected and open to the generic edit seam.
// A folded block keeps its widened range — the wrapper is the boundary.
// ---------------------------------------------------------------------------

#[test]
fn a_bare_comments_span_is_protected_to_the_section_end() {
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Comments\n\n### comment-c1\n\ntester <tester@example.com>, 2026-10-11T00:00:00Z\n\nbefore\n\n</details>\n\n## Probe heading\n\ntail after heading\n";
    let ranges = protected_ranges(text, doc_context()).unwrap();
    let heading_start = text.find("## Comments").unwrap();
    let tail_start = text.find("tail after heading").unwrap();
    let tail_end = tail_start + "tail after heading\n".len();
    assert!(
        ranges.iter().any(|range| {
            range.kind == ProtectedRangeKind::Section(ManagedSection::Comments)
                && range.start == heading_start
                && range.end >= tail_end
        }),
        "the bare Comments span is protected through the section end (the span runs to EOF): {ranges:?}"
    );
}

#[test]
fn a_folded_comments_block_keeps_its_widened_protected_range() {
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"hi\"\n```\n\n</details>\n";
    let ranges = protected_ranges(text, doc_context()).unwrap();
    let opener = text.find("<details>").unwrap();
    let closer_end = text.find("</details>").unwrap() + "</details>\n".len();
    assert!(
        ranges.iter().any(|range| {
            range.kind == ProtectedRangeKind::Section(ManagedSection::Comments)
                && range.start == opener
                && range.end == closer_end
        }),
        "the folded block keeps its widened range (opener through closer): {ranges:?}"
    );
}

#[test]
fn target_resolution_finds_an_id_split_across_two_segments() {
    let vault = temp_vault("archived-segments");
    let mut created = issue::create_issue(&vault, "Segment-split issue", None).unwrap();
    created.close("done", "2026-08-16T00:00:00Z", true).unwrap();
    issue::write_issue(&vault, &created).unwrap();

    // Hand-built layout: the snapshot in a sealed segment, the delta in
    // the current file — the id can only resolve by folding the set.
    let archive_dir = vault.issues_dir().join(".archive");
    let snapshot = nask_core::archive::archive_line(&created).unwrap();
    fs::write(
        archive_dir.join("closed-2026-10-001.jsonl"),
        format!("{snapshot}\n"),
    )
    .unwrap();
    let delta = nask_core::archive::delta_line(
        &created.id,
        "2026-09-02T10:00:00Z",
        &nask_core::archive::DeltaAction::HistoryAppend {
            text: "note: current file".to_string(),
        },
    )
    .unwrap();
    fs::write(archive_dir.join("closed.jsonl"), format!("{delta}\n")).unwrap();

    let target = resolve(&vault, &created.id).unwrap();
    match target {
        Target::ArchivedIssue { id, archive_path } => {
            assert_eq!(id, created.id);
            assert!(
                archive_path.ends_with(PathBuf::from("closed.jsonl")),
                "the candidate names the logical current file: {archive_path:?}"
            );
        }
        other => panic!("expected an archived issue, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn target_resolution_finds_a_segment_only_record() {
    let vault = temp_vault("archived-segment-only");
    let mut created = issue::create_issue(&vault, "Segment-only issue", None).unwrap();
    created.close("done", "2026-08-16T00:00:00Z", true).unwrap();
    issue::write_issue(&vault, &created).unwrap();

    let archive_dir = vault.issues_dir().join(".archive");
    let snapshot = nask_core::archive::archive_line(&created).unwrap();
    fs::remove_file(archive_dir.join("closed.jsonl")).unwrap();
    fs::write(
        archive_dir.join("closed-2026-10-001.jsonl"),
        format!("{snapshot}\n"),
    )
    .unwrap();

    let target = resolve(&vault, &created.id).unwrap();
    match target {
        Target::ArchivedIssue { archive_path, .. } => assert!(
            archive_path.ends_with(PathBuf::from("closed.jsonl")),
            "the segment maps forward to the logical current: {archive_path:?}"
        ),
        other => panic!("expected an archived issue, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A declared doc type keeps its doc KIND even when its frontmatter id is
/// not a vault address. The id shape gates the id rank alone — a document
/// that `doc show`/`doc delete` serve must not be plain Markdown to the
/// kind-gated views, or one file carries two kinds depending on the
/// surface.
#[test]
fn a_declared_type_doc_with_a_non_contract_id_keeps_its_doc_kind() {
    let vault = temp_vault("noncontract-id-kind");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("legacy-import.md");
    fs::write(
        &path,
        "---\nid: \"alpha-note\"\ntype: \"doc\"\ntitle: \"Legacy Import\"\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\nbody\n",
    )
    .unwrap();

    for form in [
        "legacy-import",
        "docs/legacy-import.md",
        "docs/legacy-import",
    ] {
        let target = resolve_doc(&vault, form).unwrap();
        assert_eq!(target.kind(), TargetKind::ImportedDoc, "form {form:?}");
        assert_eq!(target.path(), &path, "form {form:?}");
    }

    // The non-contract id is not an address on any surface.
    for input in ["alpha-note", "docs/alpha-note.md"] {
        let error = resolve_doc(&vault, input).unwrap_err();
        assert!(
            matches!(error, TargetError::NotFound(_)),
            "input {input:?} must not address the document: {error:?}"
        );
    }
    assert!(matches!(
        resolve(&vault, "alpha-note"),
        Err(TargetError::NotFound(_) | TargetError::WrongKind { .. })
    ));
    fs::remove_dir_all(&vault.root).ok();
}

/// One unreadable sibling must not take the whole vault's id resolution
/// down: the scan records which files it could not classify, keeps going,
/// and names them on a miss.
#[test]
fn a_broken_sibling_does_not_break_an_unrelated_id_lookup() {
    let vault = temp_vault("broken-sibling");
    let healthy = imported_doc(&vault, "Healthy");
    let id = healthy.field_str("id").unwrap();
    let broken = vault.docs_dir().join("broken.md");
    fs::write(&broken, "---\ntitle: [unclosed\n---\n\nbody\n").unwrap();

    // The healthy document still answers by id on both surfaces.
    let target = resolve_doc(&vault, &id).unwrap();
    assert_eq!(target.path(), &healthy.path);
    assert_eq!(target.kind(), TargetKind::ImportedDoc);
    assert!(matches!(
        resolve(&vault, &id).unwrap(),
        Target::ImportedDoc { .. }
    ));

    // A genuine miss names the file the scan could not read.
    let error = resolve_doc(&vault, "NASK-zzzzzz").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("broken.md"),
        "the miss must name the unreadable file: {message}"
    );

    // The skip must not cost the doc surface its by-name refusal: a
    // reference that names only an issue is still refused as an issue.
    let issue = issue::create_issue(&vault, "Only an issue", None).unwrap();
    match resolve_doc(&vault, &issue.id).unwrap_err() {
        TargetError::WrongKind { found, .. } => assert_eq!(found, TargetKind::LiveIssue),
        other => panic!("expected WrongKind despite the broken sibling, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A registered document carries no identity of its own: the register
/// entry is its address (D1). The representation must say so
/// structurally, so `identifier()` answers `None`, the snapshot's
/// recovery target is the path rather than an empty id, and the
/// snapshot's protection context is the registered one.
#[test]
fn a_registered_imported_doc_carries_no_identifier() {
    let vault = temp_vault("registered-identity");
    fs::write(vault.root.join("README.md"), "# Readme\n\nBody prose.\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let target = Target::ImportedDoc {
        path: vault.root.join("README.md"),
        id: None,
    };
    assert_eq!(target.kind(), TargetKind::ImportedDoc);
    assert_eq!(target.identifier(), None);

    let snapshot = Snapshot::read(&vault, &target).unwrap();
    assert!(snapshot.protection_context().is_registered());
    assert_eq!(snapshot.identifier(), None);
    assert_eq!(
        snapshot.recovery_target(),
        snapshot.path().display().to_string(),
        "the recovery target of a registered file is its path, never an empty id"
    );

    fs::remove_dir_all(&vault.root).ok();
}

/// The register membership predicate is public and speaks every spelling
/// a caller holds: the absolute path a resolved target carries, the
/// vault-relative key the register writes, and the `./`-qualified form a
/// command-line path input uses. The relative branch joins the vault root
/// before the comparison form, so `./README.md` names the same key as
/// `README.md` instead of a literal `./` key the register never contains.
#[test]
fn register_membership_reads_every_spelling_of_one_key() {
    let vault = temp_vault("register-membership-spellings");
    fs::write(vault.root.join("README.md"), "# Readme\n\nBody prose.\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    for spelling in [
        vault.root.join("README.md"),
        PathBuf::from("README.md"),
        PathBuf::from("./README.md"),
        vault.root.join("./README.md"),
    ] {
        assert_eq!(
            register_membership(&vault, &spelling),
            RegisterMembership::Registered,
            "`{}` names the register key",
            spelling.display()
        );
    }
    for spelling in [PathBuf::from("NOTES.md"), PathBuf::from("./NOTES.md")] {
        assert_eq!(
            register_membership(&vault, &spelling),
            RegisterMembership::Unregistered,
            "`{}` is outside the register",
            spelling.display()
        );
    }

    // A relative input a command holds is the same question: the
    // reference helper resolves it against the vault root before the key
    // lookup.
    assert!(registered_reference(&vault, "README.md"));
    assert!(registered_reference(&vault, "./README.md"));
    assert!(registered_reference(
        &vault,
        &vault.root.join("README.md").display().to_string()
    ));
    assert!(!registered_reference(&vault, "NOTES.md"));
    assert!(!registered_reference(&vault, "docs/README.md"));

    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// D9: one name, one document. The bare name is one stem tier over
// docs-tree documents and resolvable register keys at any depth; the path
// is a path; a stale key and an unreachable key join no candidate set.
// ---------------------------------------------------------------------------

/// `README` and `README.md` are one name and produce the same answer — for
/// a registered root file, a nested docs-tree document and a docs-root
/// document alike.
#[test]
fn one_stem_tier_serves_registered_and_docs_tree_documents() {
    let vault = temp_vault("one-stem-tier");
    fs::create_dir_all(vault.docs_dir().join("guides")).unwrap();
    fs::write(vault.root.join("README.md"), "# Readme\n\nbody\n").unwrap();
    fs::write(
        vault.docs_dir().join("guides/GUIDE.md"),
        "# Guide\n\nbody\n",
    )
    .unwrap();
    fs::write(vault.docs_dir().join("NOTES.md"), "# Notes\n\nbody\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    for (stem, expected) in [
        ("README", vault.root.join("README.md")),
        ("GUIDE", vault.docs_dir().join("guides/GUIDE.md")),
        ("NOTES", vault.docs_dir().join("NOTES.md")),
    ] {
        let suffixed = format!("{stem}.md");
        let bare = resolve(&vault, stem).unwrap();
        let with_suffix = resolve(&vault, &suffixed).unwrap();
        assert_eq!(bare.path(), with_suffix.path(), "stem {stem:?}");
        assert_eq!(
            bare.path(),
            fs::canonicalize(&expected).unwrap(),
            "stem {stem:?} names the file"
        );
        assert_eq!(
            bare.kind(),
            with_suffix.kind(),
            "stem {stem:?} keeps one kind"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A root registered `README.md` beside `docs/guides/README.md` is one
/// loud ambiguity under both bare spellings, naming both candidates; the
/// path spellings are the escapes and name each file exactly.
#[test]
fn a_shared_stem_is_a_loud_ambiguity_naming_both_candidates() {
    let vault = temp_vault("shared-stem");
    fs::create_dir_all(vault.docs_dir().join("guides")).unwrap();
    fs::write(vault.root.join("README.md"), "# Root readme\n\nbody\n").unwrap();
    fs::write(
        vault.docs_dir().join("guides/README.md"),
        "# Nested readme\n\nbody\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    for spelling in ["README", "README.md"] {
        let error = resolve(&vault, spelling).unwrap_err();
        match &error {
            TargetError::Ambiguous { candidates, .. } => {
                assert_eq!(candidates.len(), 2, "{spelling}: {error}");
                let rendered = error.to_string();
                assert!(rendered.contains("README.md"), "{spelling}: {rendered}");
                assert!(
                    rendered.contains("guides"),
                    "both candidates are named: {spelling}: {rendered}"
                );
            }
            other => panic!("`{spelling}` must be a loud ambiguity, got {other:?}"),
        }
    }

    // The escapes: each path names one file.
    let root = resolve(&vault, "./README.md").unwrap();
    assert_eq!(
        root.path(),
        fs::canonicalize(vault.root.join("README.md")).unwrap()
    );
    let nested = resolve(&vault, "docs/guides/README.md").unwrap();
    assert_eq!(
        nested.path(),
        fs::canonicalize(vault.docs_dir().join("guides/README.md")).unwrap()
    );
    // A stale key is not a candidate: once the root file is gone the docs
    // document owns the name again, with no ambiguity naming a file that
    // does not exist.
    fs::remove_file(vault.root.join("README.md")).unwrap();
    let survivor = resolve(&vault, "README").unwrap();
    assert_eq!(
        survivor.path(),
        fs::canonicalize(vault.docs_dir().join("guides/README.md")).unwrap(),
        "the surviving docs document takes the name back"
    );
    assert!(matches!(
        resolve(&vault, "./README.md"),
        Err(TargetError::NotFound(_))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

/// A register key whose stem equals a live issue id: the id leg owns the
/// bare spelling, so the file is reached by its `.md` name and by its
/// path, and the bare stem is the issue.
#[test]
fn a_register_key_with_an_issue_id_stem_is_reached_by_its_file_spellings() {
    let vault = temp_vault("id-collision");
    let issue = nask_core::issue::create_issue(&vault, "Collision", None).unwrap();
    let key = format!("{}.md", issue.id);
    fs::write(vault.root.join(&key), "# Managed readme\n\nbody\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  {key}: raw\n"),
    )
    .unwrap();

    for spelling in [key.clone(), format!("./{key}")] {
        let file = resolve(&vault, &spelling).unwrap();
        assert_eq!(file.kind(), TargetKind::ImportedDoc, "{spelling}");
        assert_eq!(file.identifier(), None, "{spelling}");
        assert_eq!(
            file.path(),
            fs::canonicalize(vault.root.join(&key)).unwrap()
        );
    }
    let bare = resolve(&vault, &issue.id).unwrap();
    assert_eq!(
        bare.kind(),
        TargetKind::LiveIssue,
        "the bare stem is the issue"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A key under a symlinked directory names no resolvable file, so it joins
/// no candidate set: the path still canonicalises to the real file, but it
/// is plain Markdown — the register never reaches it through the link.
#[cfg(unix)]
#[test]
fn a_register_key_with_a_symlinked_component_joins_no_candidate_set() {
    let vault = temp_vault("register-symlink");
    fs::create_dir_all(vault.root.join("real")).unwrap();
    fs::write(vault.root.join("real/README.md"), "# Readme\n\nbody\n").unwrap();
    if !symlink_or_skip(&vault.root.join("real"), &vault.root.join("linked")) {
        return;
    }
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  linked/README.md: raw\n"),
    )
    .unwrap();

    let target = resolve(&vault, "./linked/README.md").unwrap();
    assert_eq!(
        target.kind(),
        TargetKind::PlainMarkdown,
        "a key through a symlinked component is not resolvable: {target:?}"
    );
    assert_eq!(
        nask_core::target::resolvable_register_paths(&vault).len(),
        0,
        "a key through a symlinked component joins no candidate set"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// An id never carries a file suffix: the suffixed spelling is a file name
/// and does not reach the frontmatter-id rank.
#[test]
fn a_suffixed_id_is_a_file_spelling_not_an_id() {
    let vault = temp_vault("suffixed-id");
    let created = imported_doc(&vault, "Suffixed");
    let id = created.field_str("id").unwrap();

    let by_id = resolve(&vault, &id).unwrap();
    assert_eq!(by_id.path(), &created.path, "the bare id addresses the doc");
    assert!(
        matches!(
            resolve(&vault, &format!("{id}.md")),
            Err(TargetError::NotFound(_))
        ),
        "the suffixed spelling does not resolve by id"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The storage set is root-qualified
// ---------------------------------------------------------------------------

/// The storage trees are the record's root-qualified set: `.nask/` and
/// `.git/` at the vault root, `docs/.trash`, `issues/.archive`, and a
/// `templates` directory below the docs root. Every other `templates`
/// component is ordinary path text — an `issues/templates/` file resolves,
/// and so does a repository-root `templates/x.md`.
#[test]
fn the_storage_set_is_root_qualified() {
    let vault = temp_vault("storage-set");
    for (path, body) in [
        ("docs/templates/t.md", "# Doc template\n"),
        ("docs/.trash/gone.md", "# Gone\n"),
        ("issues/.archive/record.md", "# Record\n"),
        ("docs/.archive/user.md", "# User archive\n"),
        ("issues/templates/tpl.md", "# Issue template\n"),
        ("templates/x.md", "# Root template\n"),
        (".github/PULL_REQUEST_TEMPLATE.md", "# Pull requests\n"),
        (".nask/managed.md", "# Internal\n"),
        (".git/x.md", "# Git internals\n"),
    ] {
        let full = vault.root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, body).unwrap();
    }

    for refused in [
        "docs/templates/t.md",
        "docs/.trash/gone.md",
        "issues/.archive/record.md",
        ".nask/managed.md",
        ".git/x.md",
    ] {
        let error = resolve(&vault, refused).unwrap_err();
        assert!(
            matches!(error, TargetError::InvalidPath(_)),
            "{refused} must be a storage refusal, got: {error:?}"
        );
    }

    for served in [
        // Not storage: `templates` outside the docs root, a user's hidden
        // archive under docs, and the `.github/` tree.
        "issues/templates/tpl.md",
        "templates/x.md",
        ".github/PULL_REQUEST_TEMPLATE.md",
        "docs/.archive/user.md",
    ] {
        let target = resolve(&vault, served)
            .unwrap_or_else(|error| panic!("{served} must resolve, got: {error:?}"));
        assert_eq!(target.kind(), TargetKind::PlainMarkdown, "{served}");
    }

    // The issues archive itself stays addressable as an archive file
    // reference: the tree is the target, not a storage path to refuse. An
    // empty log yields the not-found class, never the storage refusal.
    let archive = vault.issues_dir().join(".archive/closed.jsonl");
    fs::write(&archive, "").unwrap();
    let reference = format!("{}#NASK-abc12", archive.display());
    let error = resolve(&vault, &reference)
        .err()
        .unwrap_or_else(|| panic!("an empty archive has no records: {reference}"));
    assert!(
        matches!(error, TargetError::NotFound(_)),
        "the archive tree is not a storage refusal: {error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// An issue under the issues tree's own `templates/` directory is ordinary
/// content (the directory is storage only below the docs root), so the id
/// tier serves it exactly as it serves an issue in any other subdirectory.
#[test]
fn an_issue_under_the_issues_templates_directory_resolves_by_id() {
    let vault = temp_vault("issue-templates-id");
    let created = issue::create_issue(&vault, "Template issue", None).unwrap();
    let original = issue::issue_path_for(&vault, None, created.status, &created.id, &created.slug);
    let templates = vault.issues_dir().join("templates");
    fs::create_dir_all(&templates).unwrap();
    let relocated = templates.join(original.file_name().unwrap());
    fs::rename(&original, &relocated).unwrap();

    let target = resolve(&vault, &created.id)
        .unwrap_or_else(|error| panic!("{} must resolve by id: {error}", created.id));
    assert!(matches!(target, Target::LiveIssue { .. }));
    assert_eq!(target.identifier(), Some(created.id.as_str()));
    assert_eq!(target.path(), relocated.as_path());
    fs::remove_dir_all(&vault.root).ok();
}

/// A file under `docs/.archive/` is a user's own hidden archive, not nask
/// storage (`.archive` is storage below the issues root only), so the stem
/// tier sees it exactly as it sees any other hidden docs-tree file.
#[test]
fn a_docs_archive_file_resolves_by_stem_like_any_hidden_file() {
    let vault = temp_vault("docs-archive-stem");
    let archive = vault.docs_dir().join(".archive/user.md");
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fs::write(&archive, "# User archive\n").unwrap();
    let hidden = vault.docs_dir().join(".hidden/h.md");
    fs::create_dir_all(hidden.parent().unwrap()).unwrap();
    fs::write(&hidden, "# Hidden\n").unwrap();

    for (stem, path) in [("user", &archive), ("h", &hidden)] {
        let target = resolve(&vault, stem)
            .unwrap_or_else(|error| panic!("`{stem}` must resolve by stem: {error}"));
        assert_eq!(target.kind(), TargetKind::PlainMarkdown, "{stem}");
        assert_eq!(target.path(), path.as_path(), "{stem}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The resolver's whole-tree walks build their comparison forms once per
/// walk: a bare-stem resolution and an issue-id resolution stay constant in
/// the tree size — the two name forms are nask's primary addresses, so the
/// count must not be one probe per directory entry. Mirrors the content
/// walk's pin (`walk_test`).
#[test]
fn name_and_id_resolution_build_their_comparison_forms_once() {
    use nask_core::vault::canonical_probe;

    let mut stem_counts = Vec::new();
    let mut id_counts = Vec::new();
    for files in [4usize, 40] {
        let vault = temp_vault(&format!("resolution-cost-{files}"));
        let mut stem = None;
        let mut id = None;
        for index in 0..files {
            let created = imported_doc(&vault, &format!("Note {index}"));
            let issue = issue::create_issue(&vault, &format!("Issue {index}"), None).unwrap();
            if index == 0 {
                stem = created
                    .path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned());
                id = Some(issue.id);
            }
        }
        let stem = stem.unwrap_or_else(|| panic!("a doc stem"));
        canonical_probe::reset();
        resolve(&vault, &stem).unwrap_or_else(|error| panic!("`{stem}` must resolve: {error}"));
        stem_counts.push((files, canonical_probe::count()));

        let id = id.unwrap_or_else(|| panic!("an issue id"));
        canonical_probe::reset();
        resolve(&vault, &id).unwrap_or_else(|error| panic!("`{id}` must resolve: {error}"));
        id_counts.push((files, canonical_probe::count()));
        fs::remove_dir_all(&vault.root).ok();
    }

    assert_eq!(
        stem_counts[0].1, stem_counts[1].1,
        "a bare-stem resolution's comparison-form count must not grow with the tree: {stem_counts:?}"
    );
    assert!(
        stem_counts[1].1 <= 32,
        "a stem resolution builds a few forms, not one per entry: {stem_counts:?}"
    );
    assert_eq!(
        id_counts[0].1, id_counts[1].1,
        "an id resolution's comparison-form count must not grow with the tree: {id_counts:?}"
    );
    assert!(
        id_counts[1].1 <= 32,
        "an id resolution builds a few forms, not one per entry: {id_counts:?}"
    );
}
