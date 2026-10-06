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

    let stale = doc::validate_version(&current, "sha256:stale").unwrap_err();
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

    let missing = doc::validate_version(&current, "").unwrap_err();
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
