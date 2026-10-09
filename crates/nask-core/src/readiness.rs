// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The derived dependency-readiness predicate.
//!
//! An issue is READY iff it has no open blocker — every `blocked_by`
//! target either does not resolve, or resolves to a closed issue. The
//! predicate is derived at read time (no stored state), and this module
//! is its ONE implementation, so every surface that answers a readiness
//! question answers it the same way.
//!
//! Resolution follows the house read order: a live markdown issue wins
//! over any archive record, a deleted (trash) target never blocks, and a
//! closed-archived target is satisfied. An id that resolves nowhere never
//! blocks.

use std::collections::BTreeMap;

use crate::issue::{Issue, IssueError, IssueStatus};
use crate::vault::Vault;

/// The resolution snapshot behind the readiness predicate: the
/// effective status of every id that can block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Readiness {
    /// Effective status per resolvable id: the closed archive first, the
    /// trash archive next (deleted ids leave the map — they never
    /// block), and the live markdown issues last (markdown wins over
    /// every archive record).
    statuses: BTreeMap<String, IssueStatus>,
}

/// Collect the resolution snapshot the predicate reads: the closed
/// archive, the trash archive, and the live markdown issues.
///
/// # Errors
///
/// The errors of [`crate::issue::list_issues`] and the archive reads.
pub fn gather(vault: &Vault) -> Result<Readiness, IssueError> {
    let mut statuses = BTreeMap::new();
    for record in crate::archive::closed_effective_records(vault)? {
        statuses.insert(record.id, record.status);
    }
    for record in crate::archive::trash_effective_records(vault)? {
        statuses.remove(&record.id);
    }
    for issue in crate::issue::list_issues(vault)? {
        statuses.insert(issue.id, issue.status);
    }
    Ok(Readiness { statuses })
}

impl Readiness {
    /// The open blockers of `issue`: its `blocked_by` targets that
    /// resolve to a non-closed issue, in `blocked_by` source order.
    /// Every active status — `blocked` and `deferred` included — blocks.
    #[must_use]
    pub fn open_blockers<'a>(&self, issue: &'a Issue) -> Vec<&'a str> {
        self.open_blockers_with_status(issue)
            .into_iter()
            .map(|(target, _)| target)
            .collect()
    }

    /// The open blockers of `issue` paired with their effective
    /// statuses, in `blocked_by` source order — the naming shape the
    /// close guard renders (`<id> (<status>)`).
    #[must_use]
    pub fn open_blockers_with_status<'a>(&self, issue: &'a Issue) -> Vec<(&'a str, IssueStatus)> {
        issue
            .blocked_by
            .iter()
            .filter_map(|target| {
                self.statuses
                    .get(target.as_str())
                    .filter(|status| **status != IssueStatus::Closed)
                    .map(|status| (target.as_str(), *status))
            })
            .collect()
    }

    /// Ready iff no open blocker.
    #[must_use]
    pub fn is_ready(&self, issue: &Issue) -> bool {
        self.open_blockers(issue).is_empty()
    }

    /// Retain only ready issues — the `ready` listing filter.
    pub fn retain_ready(&self, issues: &mut Vec<Issue>) {
        issues.retain(|issue| self.is_ready(issue));
    }
}
