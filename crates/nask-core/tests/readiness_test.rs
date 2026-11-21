// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Derived readiness tests: the shared predicate behind the derived
//! ready listing. An issue is ready iff no `blocked_by` target resolves
//! to a non-closed issue — live markdown wins over a stale archive
//! record, and closed, trashed, or unresolvable targets never block.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]

use nask_core::archive::{self, HydrateOptions};
use nask_core::issue::{self, Issue, IssueStatus};
use nask_core::links;
use nask_core::readiness;
use nask_core::vault::Vault;
use std::fs;

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-readiness-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

fn create_issue(vault: &Vault, title: &str) -> Issue {
    issue::create_issue(vault, title, Some("body")).unwrap()
}

/// Close an issue through the canonical write path (compacts to the
/// archive) and return the (archived) issue.
fn close_issue(vault: &Vault, mut issue: Issue) -> Issue {
    issue.close("done", "2026-08-08T00:00:00Z", false).unwrap();
    issue::write_issue(vault, &issue).unwrap();
    issue
}

/// Write a `blocked_by` edge through the dependency seam.
fn add_blocker(vault: &Vault, blocked: &Issue, blocker: &Issue) {
    let token = issue::read_issue(vault, &blocked.id).unwrap().version();
    links::issue_deps_add(vault, &blocked.id, &blocker.id, &token).unwrap();
}

/// Re-read an issue after out-of-band writes so its edge lists are fresh.
fn reread(vault: &Vault, id: &str) -> Issue {
    issue::read_issue(vault, id).unwrap()
}

#[test]
fn issue_without_blockers_is_ready() {
    let vault = temp_vault("no-edges");
    let issue = create_issue(&vault, "Free work");

    let readiness = readiness::gather(&vault).unwrap();
    assert_eq!(readiness.open_blockers(&issue), [] as [&str; 0]);
    assert!(readiness.is_ready(&issue));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn open_blocker_blocks_and_is_named_in_source_order() {
    let vault = temp_vault("open-blocker");
    let blocked = create_issue(&vault, "Blocked work");
    let first = create_issue(&vault, "First blocker");
    let second = create_issue(&vault, "Second blocker");
    add_blocker(&vault, &blocked, &first);
    add_blocker(&vault, &blocked, &second);

    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert_eq!(
        readiness.open_blockers(&blocked),
        vec![first.id.as_str(), second.id.as_str()],
        "open blockers are named in `blocked_by` source order"
    );
    assert!(!readiness.is_ready(&blocked));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn closed_blocker_does_not_block() {
    let vault = temp_vault("closed-blocker");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);
    let blocker = close_issue(&vault, blocker);

    let resolved = reread(&vault, &blocker.id);
    assert_eq!(resolved.status, IssueStatus::Closed);
    assert!(
        issue::find_issue_path(&vault, &blocker.id).is_err(),
        "the canonical close compacted the markdown file"
    );

    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert!(
        readiness.is_ready(&blocked),
        "a closed (archived) blocker never blocks"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn closed_live_markdown_blocker_does_not_block() {
    let vault = temp_vault("closed-live");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = close_issue(&vault, create_issue(&vault, "Blocker"));
    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&blocker.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();
    assert_eq!(report.hydrated.len(), 1, "{report:?}");
    assert!(
        issue::find_issue_path(&vault, &blocker.id).is_ok(),
        "the archived record is materialized back to a live markdown file"
    );

    add_blocker(&vault, &blocked, &blocker);
    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert!(
        readiness.is_ready(&blocked),
        "a closed blocker does not block whether it lives in the archive or as markdown"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unresolvable_target_does_not_block() {
    let vault = temp_vault("unresolvable");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);
    fs::remove_file(issue::find_issue_path(&vault, &blocker.id).unwrap()).unwrap();

    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert_eq!(
        blocked.blocked_by,
        vec![blocker.id],
        "the dangling edge is still declared"
    );
    assert!(
        readiness.is_ready(&blocked),
        "an unresolvable target never blocks (the link lint owns it)"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn trashed_target_does_not_block() {
    let vault = temp_vault("trashed");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);
    issue::delete_issue(&vault, &blocker.id).unwrap();
    assert!(
        archive::read_trashed(&vault, &blocker.id)
            .unwrap()
            .is_some(),
        "the delete left a trash record"
    );

    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert!(
        readiness.is_ready(&blocked),
        "a deleted target never blocks"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn trashed_target_wins_over_a_stale_archive_record() {
    let vault = temp_vault("trash-wins");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    // A closed-archive record re-appended with a non-closed status (the
    // state an archived-record re-append can leave behind) must not
    // block once the issue is deleted: trash is terminal, so the
    // deleted target never blocks.
    let blocker = close_issue(&vault, blocker);
    let mut stale = reread(&vault, &blocker.id);
    assert_eq!(stale.status, IssueStatus::Closed);
    stale.status = IssueStatus::Open;
    archive::write_archived(&vault, &stale).unwrap();
    assert_eq!(
        archive::read_closed_archived(&vault, &blocker.id)
            .unwrap()
            .expect("the re-appended record")
            .status,
        IssueStatus::Open,
        "the stale closed-log record now carries a non-closed status"
    );

    issue::delete_issue(&vault, &blocker.id).unwrap();

    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert!(
        readiness.is_ready(&blocked),
        "the deleted target wins over its stale archive record"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn active_statuses_still_block() {
    let vault = temp_vault("active-statuses");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    for status in [
        IssueStatus::Blocked,
        IssueStatus::Deferred,
        IssueStatus::InProgress,
        IssueStatus::Review,
    ] {
        let mut current = reread(&vault, &blocker.id);
        current.status = status;
        issue::write_issue(&vault, &current).unwrap();

        let readiness = readiness::gather(&vault).unwrap();
        let blocked = reread(&vault, &blocked.id);
        assert!(
            !readiness.is_ready(&blocked),
            "a {status} blocker is active and still blocks"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn direct_blockers_only_multi_hop() {
    let vault = temp_vault("multi-hop");
    let a = create_issue(&vault, "A");
    let b = create_issue(&vault, "B");
    let c = create_issue(&vault, "C");
    add_blocker(&vault, &a, &b);
    add_blocker(&vault, &b, &c);

    let readiness = readiness::gather(&vault).unwrap();
    assert!(!readiness.is_ready(&reread(&vault, &a.id)), "b is open");
    assert!(
        !readiness.is_ready(&reread(&vault, &b.id)),
        "c blocks b directly"
    );

    // Closing b readies a even though c — b's own blocker — stays open:
    // readiness reads DIRECT blockers only.
    let b = close_issue(&vault, reread(&vault, &b.id));
    assert_eq!(b.status, IssueStatus::Closed);
    let readiness = readiness::gather(&vault).unwrap();
    assert!(
        readiness.is_ready(&reread(&vault, &a.id)),
        "c is two hops away and never blocks a"
    );
    assert!(
        readiness.is_ready(&reread(&vault, &c.id)),
        "c itself has no blockers"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn live_status_wins_over_a_stale_archive_record() {
    let vault = temp_vault("live-wins");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);
    let blocker = close_issue(&vault, blocker);

    // Reopen: the live markdown is back (status open) while the closed
    // archive record survives underneath.
    let mut reopened = reread(&vault, &blocker.id);
    reopened.reopen("2026-08-08T01:00:00Z").unwrap();
    issue::write_issue(&vault, &reopened).unwrap();
    assert_eq!(
        archive::read_closed_archived(&vault, &blocker.id)
            .unwrap()
            .expect("the closed record survives the reopen")
            .status,
        IssueStatus::Closed
    );

    let readiness = readiness::gather(&vault).unwrap();
    let blocked = reread(&vault, &blocked.id);
    assert!(
        !readiness.is_ready(&blocked),
        "the live (open) record wins over the stale closed archive record"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn retain_ready_keeps_only_ready_issues() {
    let vault = temp_vault("retain");
    let free = create_issue(&vault, "Free work");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    let readiness = readiness::gather(&vault).unwrap();
    let mut issues = vec![
        reread(&vault, &free.id),
        reread(&vault, &blocked.id),
        reread(&vault, &blocker.id),
    ];
    readiness.retain_ready(&mut issues);
    let ids: Vec<&str> = issues.iter().map(|issue| issue.id.as_str()).collect();
    assert_eq!(ids, vec![free.id.as_str(), blocker.id.as_str()]);
    fs::remove_dir_all(&vault.root).ok();
}
