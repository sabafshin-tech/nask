// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Per-domain conversions of the mutation-policy seam.
//!
//! Every routed validation and write seam consumes the typed
//! [`nask_core::mutation::PreconditionError`] and folds it into its domain
//! error, so the class, the current token, and the named recovery survive
//! the hop.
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
use nask_core::edit_batch::{
    self, EditBatch, EditBatchError, EditKind, EditOperation, EditTarget, Snapshot,
};
use nask_core::issue::{self, IssueError};
use nask_core::mutation::PreconditionError;
use nask_core::target::{self, Target};
use nask_core::unified::{self, UnifiedEditError};
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mutation-{name}-{}",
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

// ---------------------------------------------------------------------------
// Doc domain
// ---------------------------------------------------------------------------

#[test]
fn doc_validate_version_folds_into_the_seam() {
    let vault = init_vault("doc-fold");
    doc::create_doc(&vault, "doc", "Target", None).unwrap();
    let current = doc::read_doc(&vault, "target").unwrap();

    let stale = doc::validate_version(&vault, &current, "sha256:stale").unwrap_err();
    let DocError::Precondition(PreconditionError::Failed {
        sent,
        current: reported,
        recovery,
        ..
    }) = &stale
    else {
        panic!("stale folds to the typed failed class: {stale:?}");
    };
    assert_eq!(sent, "sha256:stale");
    assert_eq!(reported, &current.version());
    assert_eq!(recovery.read, "read");
    assert_eq!(recovery.target, current.field_str("id").unwrap());
    assert_eq!(recovery.view, "full");

    let missing = doc::validate_version(&vault, &current, "").unwrap_err();
    assert!(
        matches!(
            missing,
            DocError::Precondition(PreconditionError::Required { .. })
        ),
        "absence folds to the typed required class: {missing:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_doc_checked_empty_token_is_the_required_class() {
    let vault = init_vault("doc-delete-required");
    let created = doc::create_doc(&vault, "doc", "Doomed", None).unwrap();
    let error = doc::delete_doc_checked(&vault, "doomed", "").unwrap_err();
    assert!(
        matches!(
            error,
            DocError::Precondition(PreconditionError::Required { .. })
        ),
        "an empty token is the required class before any read: {error:?}"
    );
    assert!(created.path.exists(), "nothing was trashed");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Issue domain
// ---------------------------------------------------------------------------

#[test]
fn issue_validate_version_folds_into_the_seam() {
    let vault = init_vault("issue-fold");
    let issue = issue::create_issue(&vault, "Seam target", None).unwrap();

    let stale = issue::validate_issue_version(&issue, "sha256:stale").unwrap_err();
    let IssueError::Precondition(PreconditionError::Failed {
        sent,
        current,
        recovery,
        ..
    }) = &stale
    else {
        panic!("stale folds to the typed failed class: {stale:?}");
    };
    assert_eq!(sent, "sha256:stale");
    assert_eq!(current, &issue.version());
    assert_eq!(recovery.read, "read");
    assert_eq!(recovery.target, issue.id);

    let missing = issue::validate_issue_version(&issue, "").unwrap_err();
    assert!(
        matches!(
            missing,
            IssueError::Precondition(PreconditionError::Required { .. })
        ),
        "absence folds to the typed required class: {missing:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_validate_version_on_disk_folds_into_the_seam() {
    let vault = init_vault("issue-disk-fold");
    let issue = issue::create_issue(&vault, "Disk seam target", None).unwrap();
    let stale = issue::validate_issue_version_on_disk(&vault, &issue, "sha256:stale").unwrap_err();
    let IssueError::Precondition(PreconditionError::Failed {
        sent,
        current,
        recovery,
        ..
    }) = &stale
    else {
        panic!("stale folds to the typed failed class: {stale:?}");
    };
    assert_eq!(sent, "sha256:stale");
    assert_eq!(current, &issue.version());
    assert_eq!(recovery.target, issue.id);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Batch domain (the lock-held re-check is the guard form)
// ---------------------------------------------------------------------------

#[test]
fn edit_batch_lock_held_stale_folds_into_the_seam() {
    let vault = init_vault("batch-fold");
    doc::create_doc(&vault, "doc", "Batch target", None).unwrap();
    let resolved = target::resolve(&vault, "batch-target").unwrap();
    let snapshot = Snapshot::read(&vault, &resolved).unwrap();
    // An empty batch with a stale token cannot be attributed to an
    // operation, so the whole-batch precondition carries the class.
    let batch = EditBatch::new("sha256:stale", Vec::new());
    let error = edit_batch::apply_batch_to_target(&vault, &snapshot, &batch).unwrap_err();
    assert!(
        matches!(
            error,
            EditBatchError::Precondition(PreconditionError::Failed { .. })
        ),
        "the lock-held re-check folds to the typed failed class: {error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_batch_stale_verdicts_render_from_the_seam() {
    let vault = init_vault("batch-verdicts");
    let path = vault.root.join("plain.md");
    fs::write(&path, "# Title\n\nbody\n").unwrap();
    let plain = Target::PlainMarkdown { path };
    let snapshot = Snapshot::read(&vault, &plain).unwrap();
    let batch = EditBatch::new(
        "sha256:stale",
        vec![EditOperation {
            kind: EditKind::Update,
            target: EditTarget::Lines { start: 3, end: 3 },
            text: "changed\n".to_string(),
        }],
    );
    let error = edit_batch::apply_batch_to_target(&vault, &snapshot, &batch).unwrap_err();
    let EditBatchError::Rejected { verdicts } = &error else {
        panic!("a stale non-empty batch rejects per operation: {error:?}");
    };
    let reason = verdicts[0]
        .reason
        .as_deref()
        .expect("a stale rejection carries its reason");
    assert_eq!(
        reason,
        format!(
            "stale version: you sent sha256:stale, current is {}",
            snapshot.version()
        ),
        "the verdict reason is the shared stale-rejection line"
    );
    assert!(
        verdicts[0]
            .suggestion
            .as_deref()
            .expect("a stale rejection carries its suggestion")
            .contains("re-read the target"),
        "the verdict suggestion is the seam's recovery: {:?}",
        verdicts[0].suggestion
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Unified domain
// ---------------------------------------------------------------------------

#[test]
fn unified_validate_version_folds_into_the_seam() {
    let vault = init_vault("unified-fold");
    doc::create_doc(&vault, "doc", "Unified target", None).unwrap();
    let resolved = target::resolve(&vault, "unified-target").unwrap();
    let snapshot = Snapshot::read(&vault, &resolved).unwrap();
    let error = unified::validate_version(&snapshot, "sha256:stale").unwrap_err();
    assert!(
        matches!(
            error,
            UnifiedEditError::Precondition(PreconditionError::Failed { .. })
        ),
        "the unified preflight folds to the typed failed class: {error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn line_seam_stale_empty_edit_folds_into_the_seam() {
    let vault = init_vault("line-fold");
    doc::create_doc(&vault, "doc", "Line target", None).unwrap();
    let error = unified::line_edit(&vault, "line-target", "sha256:stale", &[]).unwrap_err();
    assert!(
        matches!(
            error,
            UnifiedEditError::Precondition(PreconditionError::Failed { .. })
        ),
        "the line seam's whole-batch stale folds to the typed failed class: {error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Links domain (the relationship-family mutators)
// ---------------------------------------------------------------------------

#[test]
fn links_empty_token_folds_into_the_seam() {
    let vault = init_vault("links-required");
    doc::create_doc(&vault, "doc", "Link target", None).unwrap();
    let error = nask_core::links::doc_related_add(
        &vault,
        "link-target",
        nask_core::links::RelatedKind::Issue,
        "NASK-aaaaaa",
        None,
        "",
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            nask_core::links::LinksError::Precondition(PreconditionError::Required { .. })
        ),
        "an empty token is the required class before any read: {error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_stale_token_folds_the_doc_precondition() {
    let vault = init_vault("links-stale");
    doc::create_doc(&vault, "doc", "Link target", None).unwrap();
    let error = nask_core::links::doc_related_add(
        &vault,
        "link-target",
        nask_core::links::RelatedKind::Issue,
        "NASK-aaaaaa",
        None,
        "sha256:stale",
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            nask_core::links::LinksError::Doc(DocError::Precondition(
                PreconditionError::Failed { .. }
            ))
        ),
        "a stale token folds the doc precondition through the links seam: {error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A precondition failure names its target and recovery target the same
/// way the read surfaces do: a plain-Markdown or register target has no
/// id, so the path fallback is vault-relative on both seams.
#[test]
fn precondition_recovery_targets_project_id_less_paths_vault_relative() {
    fn register_raw(vault: &Vault, key: &str) {
        use std::fmt::Write as _;

        let config_path = vault.root.join(".nask/nask.yaml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        if !config.ends_with('\n') {
            config.push('\n');
        }
        let _ = write!(config, "managed_paths:\n  {key}: raw\n");
        fs::write(&config_path, config).unwrap();
    }

    let vault = init_vault("recovery-relative");

    // Plain Markdown: the snapshot and unified preflight both name the
    // vault-relative path.
    let plain_path = vault.root.join("notes/plain.md");
    fs::create_dir_all(plain_path.parent().unwrap()).unwrap();
    fs::write(&plain_path, "# Plain\n\nbody\n").unwrap();
    let plain = target::resolve(&vault, "notes/plain.md").unwrap();
    assert!(matches!(plain, Target::PlainMarkdown { .. }));
    let snapshot = Snapshot::read(&vault, &plain).unwrap();
    assert_eq!(snapshot.recovery_target(), "notes/plain.md");
    let error = unified::validate_version(&snapshot, "sha256:stale").unwrap_err();
    let UnifiedEditError::Precondition(PreconditionError::Failed {
        target, recovery, ..
    }) = &error
    else {
        panic!("a stale unified preflight folds to Failed: {error:?}");
    };
    assert_eq!(target, "notes/plain.md");
    assert_eq!(recovery.target, "notes/plain.md");
    assert!(!target.contains(&vault.root.display().to_string()));

    let error = unified::line_edit(&vault, "notes/plain.md", "sha256:stale", &[]).unwrap_err();
    let UnifiedEditError::Precondition(PreconditionError::Failed {
        target, recovery, ..
    }) = &error
    else {
        panic!("a stale line edit folds to Failed: {error:?}");
    };
    assert_eq!(target, "notes/plain.md");
    assert_eq!(recovery.target, "notes/plain.md");

    // Registered doc: the snapshot and the doc seam both project the
    // register key path.
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nAuthored body.\n").unwrap();
    register_raw(&vault, "README.md");
    let registered = target::resolve(&vault, "README.md").unwrap();
    assert!(matches!(registered, Target::ImportedDoc { .. }));
    let snapshot = Snapshot::read(&vault, &registered).unwrap();
    assert_eq!(snapshot.recovery_target(), "README.md");
    let error = unified::validate_version(&snapshot, "sha256:stale").unwrap_err();
    let UnifiedEditError::Precondition(PreconditionError::Failed {
        target, recovery, ..
    }) = &error
    else {
        panic!("a stale unified preflight folds to Failed: {error:?}");
    };
    assert_eq!(target, "README.md");
    assert_eq!(recovery.target, "README.md");
    assert!(!target.contains(&vault.root.display().to_string()));

    let doc = doc::read_doc(&vault, "README.md").unwrap();
    let error = doc::validate_version(&vault, &doc, "sha256:stale").unwrap_err();
    let DocError::Precondition(PreconditionError::Failed {
        target, recovery, ..
    }) = &error
    else {
        panic!("a stale doc preflight folds to Failed: {error:?}");
    };
    assert_eq!(target, "README.md");
    assert_eq!(recovery.target, "README.md");
    assert!(!target.contains(&vault.root.display().to_string()));

    fs::remove_dir_all(&vault.root).ok();
}

/// Parse errors raised through a vault-aware seam name the vault-relative
/// context path, never the absolute vault root.
#[test]
fn issue_parse_errors_name_the_vault_relative_context_path() {
    let vault = init_vault("parse-context-relative");
    let bad = vault.issues_dir().join("open/NASK-bad.md");
    fs::create_dir_all(bad.parent().unwrap()).unwrap();
    fs::write(&bad, "not an issue\n").unwrap();

    let error = issue::read_issue_at(&vault, &bad).unwrap_err();
    let rendered = error.to_string();
    assert!(
        rendered.contains("issues/open/NASK-bad.md"),
        "the parse context is vault-relative: {rendered}"
    );
    assert!(
        !rendered.contains(&vault.root.display().to_string()),
        "the parse context names no absolute root: {rendered}"
    );
    fs::remove_dir_all(&vault.root).ok();
}
