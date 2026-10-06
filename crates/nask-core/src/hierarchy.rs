// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Issue hierarchy: parent/child links from the `parent`
//! frontmatter field, computed at read time (never stored).
//!
//! A hierarchy edge is `child.parent = Some(parent_id)`. Any type may be a
//! parent except leaf types (the leaf rule); rollup for
//! `done_when_children_done` types (epic-style) is closed-children over
//! total children. There is no stored progress and nothing to drift —
//! `doctor` enforces the invariants, never runtime transitions.

use std::collections::HashMap;

use crate::issue::{Issue, IssueStatus};
use crate::workflow::TypeMachine;

/// Parent/child links over a set of issues.
#[derive(Debug, Default)]
pub struct Hierarchy<'a> {
    /// parent id -> child issues (sorted by id).
    children: HashMap<&'a str, Vec<&'a Issue>>,
    /// child id -> parent issue.
    parents: HashMap<&'a str, &'a Issue>,
}

/// Build the hierarchy over `issues`. Issues whose `parent` points at an
/// id outside the set stay listed under that id's children (doctor's
/// leaf/rollup checks key off the parent side) but get no parent link.
#[must_use]
pub fn build(issues: &[Issue]) -> Hierarchy<'_> {
    let mut children: HashMap<&str, Vec<&Issue>> = HashMap::new();
    let mut parents: HashMap<&str, &Issue> = HashMap::new();
    let by_id: HashMap<&str, &Issue> = issues
        .iter()
        .map(|issue| (issue.id.as_str(), issue))
        .collect();
    for issue in issues {
        if let Some(parent) = issue.parent.as_deref()
            && let Some(parent_issue) = by_id.get(parent)
        {
            parents.insert(issue.id.as_str(), *parent_issue);
        }
        if let Some(parent) = issue.parent.as_deref() {
            children.entry(parent).or_default().push(issue);
        }
    }
    for list in children.values_mut() {
        list.sort_by(|a, b| a.id.cmp(&b.id));
    }
    Hierarchy { children, parents }
}

impl<'a> Hierarchy<'a> {
    /// The parent issue of `id`, when it declares one.
    #[must_use]
    pub fn parent_of(&self, id: &str) -> Option<&'a Issue> {
        self.parents.get(id).copied()
    }

    /// The child issues of `id` (sorted by id; empty when none).
    #[must_use]
    pub fn children_of(&self, id: &str) -> &[&'a Issue] {
        self.children.get(id).map_or(&[][..], Vec::as_slice)
    }

    /// How many children `id` has.
    #[must_use]
    pub fn child_count(&self, id: &str) -> usize {
        self.children_of(id).len()
    }
}

/// A children rollup: closed children over total children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildrenRollup {
    /// Total children.
    pub total: usize,
    /// Closed children.
    pub closed: usize,
}

/// The children rollup of `issue`, when its type is
/// `done_when_children_done` and it has at least one child; `None`
/// otherwise (including unknown types).
#[must_use]
pub fn rollup_for(
    hierarchy: &Hierarchy<'_>,
    issue: &Issue,
    machine: &TypeMachine,
) -> Option<ChildrenRollup> {
    let config = machine.machine_for(&issue.r#type).ok()?;
    if !config.done_when_children_done {
        return None;
    }
    let children = hierarchy.children_of(&issue.id);
    if children.is_empty() {
        return None;
    }
    let closed = children
        .iter()
        .filter(|child| child.status == IssueStatus::Closed)
        .count();
    Some(ChildrenRollup {
        total: children.len(),
        closed,
    })
}
