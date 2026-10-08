// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Issue hierarchy tests: parent/child links from the
//! `parent` frontmatter field and children rollup for
//! `done_when_children_done` types.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use nask_core::hierarchy::{ChildrenRollup, build, rollup_for};
use nask_core::issue::{Issue, IssueStatus, Priority};
use nask_core::workflow::TypeMachine;

fn make_issue(id: &str) -> Issue {
    Issue {
        id: id.to_string(),
        title: id.to_string(),
        r#type: "task".to_string(),
        parent: None,
        status: IssueStatus::Open,
        priority: Priority::PriorityUnassigned,
        labels: vec![],
        created_at: "2026-08-01T10:00:00Z".to_string(),
        updated_at: "2026-08-01T10:00:00Z".to_string(),
        body: "Body".to_string(),
        history: vec![],
        subtasks: vec![],
        related_issues: vec![],
        supersedes: vec![],
        superseded_by: vec![],
        blocked_by: vec![],
        blocks: vec![],
        comments: vec![],
        project: None,
        slug: String::new(),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    }
}

#[test]
fn hierarchy_links_parents_and_children() {
    let epic = make_issue("NASK-ep1c");
    let mut story = make_issue("NASK-st0r");
    story.parent = Some("NASK-ep1c".to_string());
    let mut task = make_issue("NASK-t4sk");
    task.parent = Some("NASK-ep1c".to_string());
    let mut sub = make_issue("NASK-sub1");
    sub.parent = Some("NASK-t4sk".to_string());

    let issues = vec![epic, story, task, sub];
    let hierarchy = build(&issues);

    assert_eq!(hierarchy.parent_of("NASK-st0r").unwrap().id, "NASK-ep1c");
    assert_eq!(hierarchy.parent_of("NASK-ep1c"), None);
    assert_eq!(hierarchy.child_count("NASK-ep1c"), 2);
    assert_eq!(hierarchy.child_count("NASK-t4sk"), 1);
    assert_eq!(hierarchy.child_count("NASK-sub1"), 0);
    let children = hierarchy.children_of("NASK-ep1c");
    assert_eq!(
        children.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        vec!["NASK-st0r", "NASK-t4sk"],
        "children sorted by id"
    );
}

#[test]
fn rollup_counts_closed_children_for_done_when_children_done_types() {
    let machine = TypeMachine::load_from_config(
        "status_fsm: true\nstatus_sequence: open,in_progress,closed\nstatus_exit_rules: 'in_progress:closed'\ntypes:\n  task: {}\n  epic:\n    done_when_children_done: true\n",
    )
    .unwrap();
    let epic = make_issue("NASK-ep1c");
    let mut epic = epic;
    epic.r#type = "epic".to_string();
    let mut story1 = make_issue("NASK-st01");
    story1.parent = Some("NASK-ep1c".to_string());
    story1.status = IssueStatus::Closed;
    let mut story2 = make_issue("NASK-st02");
    story2.parent = Some("NASK-ep1c".to_string());

    let issues = vec![epic.clone(), story1, story2];
    let hierarchy = build(&issues);

    assert_eq!(
        rollup_for(&hierarchy, &epic, &machine),
        Some(ChildrenRollup {
            total: 2,
            closed: 1
        })
    );

    // Non-done_when_children_done types get no rollup.
    let mut task = make_issue("NASK-t4sk");
    task.parent = Some("NASK-ep1c".to_string());
    let with_child = vec![epic.clone(), task];
    let hierarchy = build(&with_child);
    assert_eq!(
        rollup_for(&hierarchy, &epic, &machine),
        Some(ChildrenRollup {
            total: 1,
            closed: 0
        })
    );
    let plain = make_issue("NASK-pla1");
    let with_plain = vec![epic, plain.clone()];
    let hierarchy = build(&with_plain);
    assert_eq!(
        rollup_for(&hierarchy, &plain, &machine),
        None,
        "task has no rollup"
    );

    // No children -> no rollup even for done_when_children_done types.
    let empty_epic = make_issue("NASK-ep00");
    let mut empty_epic = empty_epic;
    empty_epic.r#type = "epic".to_string();
    let alone = vec![empty_epic.clone()];
    let hierarchy = build(&alone);
    assert_eq!(rollup_for(&hierarchy, &empty_epic, &machine), None);
}
