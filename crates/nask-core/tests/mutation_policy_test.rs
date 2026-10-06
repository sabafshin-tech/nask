// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The mutation-policy seam tests.
//!
//! Two layers:
//!
//! - seam unit behaviour — `mutation::check` / `check_with_class`, the
//!   typed `precondition_required` / `precondition_failed` classes, the
//!   named recovery call, and the per-op guard classes;
//! - per-domain conversions — every routed validation seam consumes the
//!   typed outcome and folds it into its domain error.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use nask_core::mutation::{self, GuardClass, GuardOutcome, Precondition, PreconditionError};

// ---------------------------------------------------------------------------
// Seam: check
// ---------------------------------------------------------------------------

#[test]
fn check_accepts_the_current_token() {
    assert!(mutation::check("sha256:abc", Some("sha256:abc"), "docs/x.md").is_ok());
}

#[test]
fn check_absent_token_is_the_required_class() {
    let error = mutation::check("sha256:abc", None, "docs/x.md").unwrap_err();
    assert_eq!(error.class(), "precondition_required");
    let PreconditionError::Required {
        target,
        current,
        recovery,
    } = &error
    else {
        panic!("expected the required class, got {error:?}");
    };
    assert_eq!(target, "docs/x.md");
    assert_eq!(current.as_deref(), Some("sha256:abc"));
    assert_eq!(recovery.read, "read");
    assert_eq!(recovery.target, "docs/x.md");
    assert_eq!(recovery.view, "full");
    assert!(
        error.reason().contains("required"),
        "reason names the missing requirement: {}",
        error.reason()
    );
    assert!(
        error.suggestion().contains("read"),
        "suggestion names the recovery: {}",
        error.suggestion()
    );
}

#[test]
fn check_empty_token_is_absence_not_stale() {
    // The transport convention: an empty caller token is absence. The
    // class must be `precondition_required`, never a bogus stale pair
    // (`sent == ""`), so the caller sees what to do.
    let error = mutation::check("sha256:abc", Some(""), "docs/x.md").unwrap_err();
    assert_eq!(error.class(), "precondition_required");
    assert!(
        !error.reason().contains("you sent"),
        "an absent token must not render a stale comparison: {}",
        error.reason()
    );
}

#[test]
fn check_mismatch_is_the_failed_class() {
    let error =
        mutation::check("sha256:current", Some("sha256:sent"), "issues/NASK-1.md").unwrap_err();
    assert_eq!(error.class(), "precondition_failed");
    let PreconditionError::Failed {
        target,
        sent,
        current,
        recovery,
    } = &error
    else {
        panic!("expected the failed class, got {error:?}");
    };
    assert_eq!(target, "issues/NASK-1.md");
    assert_eq!(sent, "sha256:sent");
    assert_eq!(current, "sha256:current");
    assert_eq!(recovery.read, "read");
    assert_eq!(recovery.target, "issues/NASK-1.md");
    assert_eq!(recovery.view, "full");
    assert!(
        error
            .reason()
            .contains("stale version: you sent sha256:sent"),
        "the NASK-sy70 reason names the caller token first: {}",
        error.reason()
    );
    assert!(error.reason().contains("current is sha256:current"));
    assert!(
        error.suggestion().contains("re-read"),
        "suggestion names the recovery: {}",
        error.suggestion()
    );
}

#[test]
fn required_constructor_carries_no_snapshot() {
    let error = PreconditionError::required("docs/x.md");
    assert_eq!(error.class(), "precondition_required");
    assert_eq!(error.target(), "docs/x.md");
    assert_eq!(error.current(), None);
    assert_eq!(error.sent(), None);
    assert_eq!(error.recovery().target, "docs/x.md");
}

#[test]
fn accessors_expose_the_typed_outcome() {
    let failed = mutation::check("sha256:current", Some("sha256:sent"), "t").unwrap_err();
    assert_eq!(failed.current(), Some("sha256:current"));
    assert_eq!(failed.sent(), Some("sha256:sent"));
    assert_eq!(failed.target(), "t");
    assert_eq!(failed.recovery().read, "read");
}

// ---------------------------------------------------------------------------
// Seam: class-aware entry (per-op guard classes)
// ---------------------------------------------------------------------------

#[test]
fn check_with_class_mandatory_absent_is_required() {
    let error =
        mutation::check_with_class(GuardClass::Mandatory, "sha256:abc", None, "t").unwrap_err();
    assert_eq!(error.class(), "precondition_required");
}

#[test]
fn check_with_class_optional_absent_proceeds_unsupplied() {
    // Absence on a relaxed class is not a rejection — the operation may
    // proceed through the internal in-call CAS read-modify-write; the
    // seam only classifies the outcome.
    assert_eq!(
        mutation::check_with_class(GuardClass::OptionalHonoured, "sha256:abc", None, "t").unwrap(),
        GuardOutcome::Unsupplied
    );
}

#[test]
fn check_with_class_optional_supplied_is_still_enforced() {
    assert_eq!(
        mutation::check_with_class(
            GuardClass::OptionalHonoured,
            "sha256:abc",
            Some("sha256:abc"),
            "t"
        )
        .unwrap(),
        GuardOutcome::Checked
    );
    let error = mutation::check_with_class(
        GuardClass::OptionalHonoured,
        "sha256:abc",
        Some("sha256:old"),
        "t",
    )
    .unwrap_err();
    assert_eq!(error.class(), "precondition_failed");
}

#[test]
fn check_with_class_anchor_only_absent_skips_the_whole_file_guard() {
    // Anchor-only opts out of the whole-file precondition; the anchor
    // resolution itself is the guard.
    assert_eq!(
        mutation::check_with_class(GuardClass::AnchorOnly, "sha256:abc", None, "t").unwrap(),
        GuardOutcome::AnchorOnly
    );
}

#[test]
fn check_with_class_anchor_only_supplied_still_honours_the_token() {
    assert_eq!(
        mutation::check_with_class(
            GuardClass::AnchorOnly,
            "sha256:abc",
            Some("sha256:abc"),
            "t"
        )
        .unwrap(),
        GuardOutcome::Checked
    );
    assert!(
        mutation::check_with_class(
            GuardClass::AnchorOnly,
            "sha256:abc",
            Some("sha256:old"),
            "t"
        )
        .is_err()
    );
}

// ---------------------------------------------------------------------------
// Seam: Precondition model
// ---------------------------------------------------------------------------

#[test]
fn precondition_explicit_normalizes_the_empty_token() {
    assert_eq!(
        Precondition::explicit("sha256:abc").sent(),
        Some("sha256:abc")
    );
    assert_eq!(Precondition::explicit("").sent(), None);
}
