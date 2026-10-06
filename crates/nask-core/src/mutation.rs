// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The ONE mutation-freshness policy seam.
//!
//! Every mutator on every transport resolves its precondition here;
//! frontends never implement policy. The policy is a single comparison —
//! the caller's sent version token (or its declared absence) against the
//! target's current version — plus the typed outcome that carries the
//! class, the current token, and the named recovery call.
//!
//! # Contract
//!
//! - [`check`] is the one mandatory check: absence (or an empty token,
//!   the transport convention for absence) is [`PreconditionError::Required`]
//!   (`precondition_required`); a mismatch is [`PreconditionError::Failed`]
//!   (`precondition_failed`) naming the sent and the current token.
//! - [`check_with_class`] is the class-aware entry: a caller
//!   surface declares its operation's guard class — [`GuardClass::Mandatory`],
//!   [`GuardClass::OptionalHonoured`] (append/insert classes; absence
//!   proceeds through the internal in-call CAS read-modify-write), or
//!   [`GuardClass::AnchorOnly`] (the `search_replace` opt-out). A
//!   supplied token is always compared and enforced,
//!   whatever the class.
//! - The per-domain errors fold the typed outcome
//!   (`DocError` / `IssueError` / `EditBatchError` / `UnifiedEditError`
//!   each carry a [`PreconditionError`] arm), so the rejection class
//!   survives every routing hop and a frontend only renders.
//!
//! The write-boundary lock-held re-checks are the guard form of the same
//! check: the caller's expected version against the under-lock re-read.
//! `Session` state is C-re-entry-only and deliberately not modelled.

use std::fmt;

use thiserror::Error;

/// The wire class of a failed precondition: the token was required and
/// absent (`precondition_required`, the 428 analog) or present and stale
/// (`precondition_failed`, the 412 analog).
pub const REQUIRED_CLASS: &str = "precondition_required";
/// The stale-token class (see [`REQUIRED_CLASS`]).
pub const FAILED_CLASS: &str = "precondition_failed";

/// The caller's declared precondition on a target's freshness.
///
/// [`Precondition::Explicit`] is the backbone — an explicit
/// content-hash version token. A session handle is deliberately not
/// modelled: Option C is excluded with a re-entry rule, and
/// re-entry would add its arm here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Precondition {
    /// A caller-supplied content-hash version token.
    Explicit {
        /// The token the caller sent.
        version: String,
    },
}

impl Precondition {
    /// Construct an explicit precondition from a caller token.
    #[must_use]
    pub fn explicit(version: impl Into<String>) -> Self {
        Self::Explicit {
            version: version.into(),
        }
    }

    /// The sent token as the seam consumes it: `None` for absence (an
    /// empty token is absence — the transport convention).
    #[must_use]
    pub fn sent(&self) -> Option<&str> {
        match self {
            Self::Explicit { version } => sent_token(version),
        }
    }
}

/// The named recovery call a rejected caller can run: the read call, the
/// target to pass it, and the cheapest view that carries the token (the
/// GitHub-MCP recovery shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryCall {
    /// The read surface name (`"read"` on both transports).
    pub read: &'static str,
    /// The target reference to read (the caller-facing id or path).
    pub target: String,
    /// The read view — `"full"` carries the token; the acquisition
    /// work may point at the cheaper map view.
    pub view: &'static str,
}

impl RecoveryCall {
    /// The read call for `target`, naming the full view.
    #[must_use]
    pub fn read_full(target: impl Into<String>) -> Self {
        Self {
            read: "read",
            target: target.into(),
            view: "full",
        }
    }
}

/// The typed precondition outcome. `Required` is the token-was-absent
/// class (carrying the current token when a snapshot exists);
/// `Failed` is the sent-versus-current mismatch. Both carry the named
/// recovery call.
///
/// The recovery call is boxed: the error is returned across every
/// mutator signature, and the box keeps it under clippy's
/// `result_large_err` threshold without changing the
/// [`RecoveryCall`] shape ([`Self::recovery`] hands back the call).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PreconditionError {
    /// No version token was supplied where the operation's class
    /// requires one.
    #[error("missing version token for {target}: required at the boundary; re-read and retry")]
    Required {
        /// The caller-facing target reference.
        target: String,
        /// The target's current token, when a snapshot exists.
        current: Option<String>,
        /// The named recovery call.
        recovery: Box<RecoveryCall>,
    },
    /// The supplied token no longer matches the target's current bytes.
    #[error("stale version: you sent {sent}, current is {current} — re-read the target and retry")]
    Failed {
        /// The caller-facing target reference.
        target: String,
        /// The token the caller sent.
        sent: String,
        /// The target's current token.
        current: String,
        /// The named recovery call.
        recovery: Box<RecoveryCall>,
    },
}

impl PreconditionError {
    /// The typed required outcome for a token detected absent before a
    /// snapshot exists (the pre-read empty checks).
    #[must_use]
    pub fn required(target: &str) -> Self {
        Self::Required {
            target: target.to_string(),
            current: None,
            recovery: Box::new(RecoveryCall::read_full(target)),
        }
    }

    /// The typed failed outcome for a compare-and-swap that already lost:
    /// the guard form for sites holding both the sent and the current
    /// token after the loss (the lock-held write seams). Call sites
    /// use [`check`] instead — this constructor only builds the outcome.
    #[must_use]
    pub fn failed(target: &str, sent: &str, current: &str) -> Self {
        Self::Failed {
            target: target.to_string(),
            sent: sent.to_string(),
            current: current.to_string(),
            recovery: Box::new(RecoveryCall::read_full(target)),
        }
    }

    /// The stable wire class: `precondition_required` /
    /// `precondition_failed` (the sixth telemetry field emitted).
    #[must_use]
    pub const fn class(&self) -> &'static str {
        match self {
            Self::Required { .. } => REQUIRED_CLASS,
            Self::Failed { .. } => FAILED_CLASS,
        }
    }

    /// The caller-facing target reference.
    #[must_use]
    pub fn target(&self) -> &str {
        match self {
            Self::Required { target, .. } | Self::Failed { target, .. } => target,
        }
    }

    /// The target's current token, when one exists.
    #[must_use]
    pub fn current(&self) -> Option<&str> {
        match self {
            Self::Required { current, .. } => current.as_deref(),
            Self::Failed { current, .. } => Some(current),
        }
    }

    /// The token the caller sent, when one was sent.
    #[must_use]
    pub fn sent(&self) -> Option<&str> {
        match self {
            Self::Required { .. } => None,
            Self::Failed { sent, .. } => Some(sent),
        }
    }

    /// The named recovery call.
    #[must_use]
    pub fn recovery(&self) -> &RecoveryCall {
        match self {
            Self::Required { recovery, .. } | Self::Failed { recovery, .. } => recovery,
        }
    }

    /// The per-operation verdict reason line (the prescribed wording: the
    /// CALLER's token is named first, never the inverted `expected`
    /// phrasing).
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::Required { .. } => "missing version token: required at the boundary".to_string(),
            Self::Failed { sent, current, .. } => {
                format!("stale version: you sent {sent}, current is {current}")
            }
        }
    }

    /// The per-operation verdict recovery suggestion.
    #[must_use]
    pub const fn suggestion(&self) -> &'static str {
        match self {
            Self::Required { .. } => {
                "read the target to fetch its current version token, then retry"
            }
            Self::Failed { .. } => "re-read the target to fetch a fresh version token, then retry",
        }
    }
}

impl fmt::Display for RecoveryCall {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} {} (view {})",
            self.read, self.target, self.view
        )
    }
}

/// The per-op guard class: what contract the operation falls
/// under, declared by the caller surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardClass {
    /// Whole-object writes, coordinate splices, index-addressed ops,
    /// set/remove ops, lifecycle ops, multi-entity writes: the token is
    /// mandatory.
    Mandatory,
    /// Append/insert classes with self-contained intent: the token is
    /// optional; absence triggers the internal in-call CAS read-modify-write
    /// (the relaxed class), and a supplied token is still enforced.
    OptionalHonoured,
    /// The `search_replace` anchor-only opt-out: no
    /// whole-file guard; the anchor resolution is the check.
    AnchorOnly,
}

impl GuardClass {
    /// Whether the class permits a tokenless call (the relaxed
    /// relaxed append/insert classes — the seam proceeds through the
    /// internal in-call CAS read-modify-write; a supplied token is
    /// still enforced).
    #[must_use]
    pub const fn is_relaxed(self) -> bool {
        matches!(self, Self::OptionalHonoured)
    }
}

/// What the class-aware entry decided. The comparison itself is the one
/// check; the outcome tells the caller what to do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardOutcome {
    /// A supplied token was compared against the current token and
    /// matched.
    Checked,
    /// An optional-and-honoured class with no token: the operation may
    /// proceed through the internal in-call CAS read-modify-write.
    Unsupplied,
    /// An anchor-only class with no token: the operation resolves its
    /// anchor against live bytes; no whole-file guard applies.
    AnchorOnly,
}

/// The one check: validate the sent version against the current version.
///
/// # Errors
///
/// [`PreconditionError::Required`] when `sent` is absent (or empty);
/// [`PreconditionError::Failed`] when it differs from `current`.
pub fn check(current: &str, sent: Option<&str>, target: &str) -> Result<(), PreconditionError> {
    let Some(sent) = sent.and_then(sent_token) else {
        return Err(PreconditionError::Required {
            target: target.to_string(),
            current: Some(current.to_string()),
            recovery: Box::new(RecoveryCall::read_full(target)),
        });
    };
    if sent != current {
        return Err(PreconditionError::Failed {
            target: target.to_string(),
            sent: sent.to_string(),
            current: current.to_string(),
            recovery: Box::new(RecoveryCall::read_full(target)),
        });
    }
    Ok(())
}

/// The class-aware entry: run the one check under the
/// operation's declared guard class.
///
/// A supplied token is always compared and enforced, whatever the class
/// (optional-and-honoured). Absence is a rejection only for
/// [`GuardClass::Mandatory`]; the relaxed classes return their outcome so
/// the caller can proceed through the internal in-call CAS read-modify-write
/// ([`GuardOutcome::Unsupplied`]) or anchor resolution
/// ([`GuardOutcome::AnchorOnly`]).
///
/// # Errors
///
/// [`PreconditionError::Required`] for a mandatory class with no token;
/// [`PreconditionError::Failed`] for any class when a supplied token is
/// stale.
pub fn check_with_class(
    class: GuardClass,
    current: &str,
    sent: Option<&str>,
    target: &str,
) -> Result<GuardOutcome, PreconditionError> {
    if sent.and_then(sent_token).is_none() {
        return match class {
            GuardClass::Mandatory => Err(PreconditionError::Required {
                target: target.to_string(),
                current: Some(current.to_string()),
                recovery: Box::new(RecoveryCall::read_full(target)),
            }),
            GuardClass::OptionalHonoured => Ok(GuardOutcome::Unsupplied),
            GuardClass::AnchorOnly => Ok(GuardOutcome::AnchorOnly),
        };
    }
    check(current, sent, target).map(|()| GuardOutcome::Checked)
}

/// Normalize a caller token: an empty token is absence (the transport
/// convention every frontend shares).
fn sent_token(token: &str) -> Option<&str> {
    (!token.is_empty()).then_some(token)
}

/// The public absence probe: `true` when the caller
/// supplied NO token (an empty token is absence — the transport
/// convention). The element seam uses it to decide the relaxed-class
/// in-call CAS path; the comparison itself stays in [`check`] /
/// [`check_with_class`].
#[must_use]
pub fn sent_token_of(version: &str) -> Option<&str> {
    sent_token(version)
}
