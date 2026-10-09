// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The opt-in dependency close guard (`deps.close_gating`).
//!
//! `block` refuses an explicit close while an open blocker exists —
//! before any mutation, naming the open blockers; `report` lets the
//! close proceed with a bounded warning naming them; `off` (the
//! default) keeps the pre-guard behaviour. `force` is the existing
//! close-bypass axis: it overrides the `block` refusal, while a
//! `report` warning is informational and rides a forced close too.
//!
//! The guard answers its question through [`crate::readiness`] — the
//! same predicate the ready listing reads — so readiness and the close
//! guard can never disagree. Only `blocked_by` edges gate: the `blocked`
//! status is never a close condition, and a missing, deleted, or closed
//! blocker target never blocks. Every close entry point runs
//! [`evaluate`] before it mutates — the close operation through
//! [`close_issue`], and a status write through [`set_status`].

use crate::issue::{Issue, IssueError, IssueStatus};
use crate::readiness;
use crate::vault::Vault;
use crate::warning::{Warning, WarningSeverity};
use crate::workflow::StatusMachine;

/// The `deps.close_gating` policy: how an explicit close treats open
/// blockers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloseGating {
    /// No guard: the close proceeds (the default).
    #[default]
    Off,
    /// The close proceeds with a bounded warning naming the open blockers.
    Report,
    /// The close is refused while an open blocker exists (`force` overrides).
    Block,
}

impl CloseGating {
    /// Parse the config value (`off` | `report` | `block`). Unknown values
    /// yield `None` — the caller refuses loudly, never falling back
    /// silently.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "report" => Some(Self::Report),
            "block" => Some(Self::Block),
            _ => None,
        }
    }

    /// The wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Report => "report",
            Self::Block => "block",
        }
    }
}

/// Close `issue` through the ONE guarded seam every explicit close routes
/// through: the dependency close guard evaluates first (over the shared
/// readiness predicate), then the close runs under the vault's status
/// machine.
///
/// `force` overrides a `block` refusal; a `report` warning is
/// informational and still rides a forced close.
///
/// Returns the report-mode warning naming the open blockers when the
/// close proceeded under `report` with open blockers, `None` otherwise.
///
/// # Errors
///
/// [`IssueError::OpenBlockers`] when the guard refuses the close
/// (`deps.close_gating: block` and an open blocker exists) — the refusal
/// runs before any mutation and names the blockers; the errors of
/// [`crate::readiness::gather`] and of [`Issue::close_checked`] /
/// [`Issue::close`].
pub fn close_issue(
    vault: &Vault,
    issue: &mut Issue,
    reason: &str,
    now: &str,
    machine: &StatusMachine,
    force: bool,
) -> Result<Option<Warning>, IssueError> {
    let warning = evaluate(vault, issue, force)?;
    if machine.fsm {
        issue.close_checked(reason, now, machine, force)?;
    } else {
        issue.close(reason, now, force)?;
    }
    Ok(warning)
}

/// Set `issue`'s status through the ONE guarded seam every status write
/// routes through: a write that lands on `closed` evaluates the
/// dependency close guard first (over the shared readiness predicate),
/// then the machine applies the write.
///
/// `force` overrides a `block` refusal; a `report` warning is
/// informational and still rides a forced write.
///
/// Returns the report-mode warning naming the open blockers when the
/// write landed on `closed` under `report` with open blockers, `None`
/// otherwise.
///
/// # Errors
///
/// [`IssueError::OpenBlockers`] when the guard refuses the write
/// (`deps.close_gating: block` and an open blocker exists) — the refusal
/// runs before any mutation and names the blockers; the errors of
/// [`crate::readiness::gather`] and of [`Issue::set_status_checked`] /
/// [`Issue::set_status`].
pub fn set_status(
    vault: &Vault,
    issue: &mut Issue,
    status: IssueStatus,
    now: &str,
    machine: &StatusMachine,
    force: bool,
) -> Result<Option<Warning>, IssueError> {
    let warning = if status == IssueStatus::Closed {
        evaluate(vault, issue, force)?
    } else {
        None
    };
    if machine.fsm {
        issue.set_status_checked(status, now, machine)?;
    } else {
        issue.set_status(status, now)?;
    }
    Ok(warning)
}

/// Evaluate the dependency close guard for one explicit close of `issue`
/// (the `deps.close_gating` policy over the shared readiness predicate).
/// Every close entry point — the close operation and a status write that
/// lands on `closed` — runs this before it mutates.
///
/// `force` answers a refusal: it overrides `block` only. A `report`
/// warning is informational — a forced close still names what stayed
/// open.
///
/// Returns the report-mode warning naming the open blockers when the
/// guard permits the close with blockers open, `None` otherwise.
///
/// # Errors
///
/// [`IssueError::OpenBlockers`] when `deps.close_gating: block` refuses;
/// the errors of [`crate::readiness::gather`] and
/// [`Vault::close_gating`].
pub fn evaluate(vault: &Vault, issue: &Issue, force: bool) -> Result<Option<Warning>, IssueError> {
    let mode = vault.close_gating()?;
    if mode == CloseGating::Off || (mode == CloseGating::Block && force) {
        return Ok(None);
    }
    let readiness = readiness::gather(vault)?;
    let blockers: Vec<String> = readiness
        .open_blockers_with_status(issue)
        .into_iter()
        .map(|(id, status)| format!("{id} ({status})"))
        .collect();
    if blockers.is_empty() {
        return Ok(None);
    }
    match mode {
        // Handled above; the arm keeps the match exhaustive.
        CloseGating::Off => Ok(None),
        CloseGating::Block => Err(IssueError::OpenBlockers { blockers }),
        CloseGating::Report => Ok(Some(report_warning(vault, issue, &blockers))),
    }
}

/// The `report`-mode warning: the close proceeded with these open
/// blockers. The path is the issue's POST-close location — the close
/// compacts the live file into the closed archive, so the pre-close
/// path would not resolve for a caller that follows it.
fn report_warning(vault: &Vault, issue: &Issue, blockers: &[String]) -> Warning {
    let archive = crate::archive::closed_archive_path_for(vault, issue.project.as_deref());
    let path = format!(
        "{}#{}",
        crate::graph::vault_relative_path(vault, &archive),
        issue.id
    );
    Warning::new(
        "BLOCKED-OPEN",
        WarningSeverity::Warning,
        path,
        0,
        0,
        format!("closed with open blocker(s): {}", blockers.join(", ")),
    )
}
