// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The opt-in dependency close guard (`deps.close_gating`).
//!
//! `block` refuses an explicit close while an open blocker exists —
//! before any mutation, naming the open blockers; `report` lets the
//! close proceed with a bounded warning naming them; `off` (the
//! default) keeps the pre-guard behaviour. `force` is the existing
//! close-bypass axis and bypasses the guard entirely.
//!
//! The guard answers its question through [`crate::readiness`] — the
//! same predicate the ready listing reads — so readiness and the close
//! guard can never disagree. Only `blocked_by` edges gate: the `blocked`
//! status is never a close condition, and a missing, deleted, or closed
//! blocker target never blocks. Every close entry point runs
//! [`evaluate`] before it mutates — the close operation through
//! [`close_issue`], and a status write that lands on `closed` through
//! the transports' status arm.

use crate::issue::{Issue, IssueError};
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
/// `force` bypasses the guard entirely.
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

/// Evaluate the dependency close guard for one explicit close of `issue`
/// (the `deps.close_gating` policy over the shared readiness predicate).
/// Every close entry point — the close operation and a status write that
/// lands on `closed` — runs this before it mutates; `force` bypasses the
/// guard entirely.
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
    if force {
        return Ok(None);
    }
    let mode = vault.close_gating()?;
    if mode == CloseGating::Off {
        return Ok(None);
    }
    let readiness = readiness::gather(vault)?;
    let blockers: Vec<String> = readiness
        .open_blockers(issue)
        .into_iter()
        .map(str::to_string)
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
/// blockers.
fn report_warning(vault: &Vault, issue: &Issue, blockers: &[String]) -> Warning {
    let path = crate::issue::find_issue_path(vault, &issue.id).map_or_else(
        |_| format!("issues/{}.md", issue.id),
        |path| crate::graph::vault_relative_path(vault, &path),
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
