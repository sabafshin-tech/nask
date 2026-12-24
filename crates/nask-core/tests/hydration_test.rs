// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Hybrid hydration tests: in-memory reads of archived
//! issues (never a file write), materialize-on-edit, and the
//! write-path contract for archived records — re-append while closed
//! (last-line-wins), materialize when the status becomes active.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::archive;
use nask_core::issue::{self, IssueStatus};
use nask_core::subtask;
use nask_core::vault::Vault;
use std::fs;

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-hydration-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

/// The canonical close flow the CLI uses: `read → close → write_issue`,
/// with compaction inside `write_issue`.
fn create_and_close(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    let mut issue = nask_core::issue::create_issue(vault, title, Some("body text")).unwrap();
    issue
        .close("done", "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(vault, &issue).unwrap();
    issue
}

/// Every markdown issue file under `issues/` (archive records excluded).
fn markdown_issue_files(vault: &Vault) -> Vec<std::path::PathBuf> {
    nask_core::index::markdown_files(vault, &vault.issues_dir()).unwrap()
}

// ---------------------------------------------------------------------------
// read: in-memory render from the JSONL line, NO file write
// ---------------------------------------------------------------------------

#[test]
fn read_of_archived_issue_creates_no_file() {
    let vault = temp_vault("read-nofile");
    let closed = create_and_close(&vault, "Read me");

    // The close compacted the markdown away.
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "closed issue must not leave a markdown file"
    );

    // The archived record resolves through the normal read path...
    let issue = issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(issue.status, IssueStatus::Closed);
    assert_eq!(issue.title, "Read me");

    // ...and renders in memory — the read must not materialize a file.
    let rendered = issue::render_issue(&issue);
    assert!(
        rendered.contains("## Description"),
        "render must produce markdown"
    );
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "show/read must never write a file for an archived issue"
    );
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}.md", closed.id))
            .is_file(),
        "no file may exist after a pure read"
    );
}

// ---------------------------------------------------------------------------
// materialize-on-edit: archived closed → issues/closed/<id>.md, status kept
// ---------------------------------------------------------------------------

#[test]
fn edit_of_archived_closed_materializes_to_closed_subdir() {
    let vault = temp_vault("edit-closed");
    let closed = create_and_close(&vault, "Edit me");

    let issue = issue::read_issue(&vault, &closed.id).unwrap();
    let path = issue::materialize_issue(&vault, &issue).unwrap();

    let expected = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", closed.id, closed.slug));
    assert_eq!(path, expected, "materialize must land in the status subdir");
    assert!(path.is_file(), "materialize must write the markdown file");

    // The record is preserved verbatim: same status (closed), same body.
    let text = fs::read_to_string(&path).unwrap();
    let reparsed = issue::parse_issue(&path.display().to_string(), &text).unwrap();
    assert_eq!(reparsed.id, closed.id);
    assert_eq!(reparsed.status, IssueStatus::Closed);
    assert_eq!(reparsed.body, closed.body);
    // read_issue now resolves markdown-first, and the archive record is
    // shadowed (not removed) — the file is the live copy again.
    let read_back = issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Closed);
}

#[test]
fn noop_edit_keeps_materialized_file() {
    let vault = temp_vault("edit-noop");
    let closed = create_and_close(&vault, "Noop me");

    let issue = issue::read_issue(&vault, &closed.id).unwrap();
    let path = issue::materialize_issue(&vault, &issue).unwrap();

    // Policy: a no-op edit keeps the
    // materialized file — an edited issue is by definition active again,
    // so there is nothing to revert to the archive. The file must exist
    // and stay resolvable.
    assert!(path.is_file(), "no-op edit must keep the materialized file");
    let read_back = issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(read_back.id, closed.id);
}

// ---------------------------------------------------------------------------
// The archive replay path end-to-end: post-close comment delta records fold
// back to the effective record and materialize to the canonical v2 file
// block, with the JSONL record shape unchanged.
// ---------------------------------------------------------------------------

#[test]
fn archived_comment_deltas_replay_to_the_canonical_v2_file_block() {
    let vault = temp_vault("hydrate-v2-comments");
    let id = create_and_close(&vault, "Hydrate comments").id;

    // Two post-close comment writes append `comment_add` deltas: a
    // top-level comment whose body carries a level-2 heading line, and a
    // reply.
    archive::archive_comment_add(
        &vault,
        &id,
        "first line\n\n## Step one\n\ndetail",
        "tester <t@example.com>",
        "2026-08-05T01:00:00Z",
        None,
    )
    .unwrap();
    let reply = archive::archive_comment_add(
        &vault,
        &id,
        "reply body",
        "tester <t@example.com>",
        "2026-08-05T02:00:00Z",
        Some("c1"),
    )
    .unwrap();
    assert_eq!(reply.id, "c1-r1");

    // The JSONL shape is unchanged: one snapshot followed by two
    // `comment_add` deltas.
    let log = fs::read_to_string(archive::archive_path_for_log(&vault, "closed.jsonl")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(lines[0].contains(r#""kind":"snapshot""#), "{}", lines[0]);
    for line in &lines[1..] {
        assert!(
            line.contains(r#""kind":"delta""#) && line.contains(r#""action":"comment_add""#),
            "delta record shape unchanged: {line}"
        );
    }

    // The folded record materializes to the canonical v2 block.
    let effective = archive::read_archived(&vault, &id)
        .unwrap()
        .expect("effective record");
    assert_eq!(effective.comments.len(), 1, "{effective:?}");
    assert_eq!(effective.comments[0].replies.len(), 1, "{effective:?}");
    let path = issue::materialize_issue(&vault, &effective).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(
            "### comment-c1\n\ntester <t@example.com>, 2026-08-05T01:00:00Z\n\nfirst line\n\n## Step one\n\ndetail"
        ),
        "the canonical block renders: {text}"
    );
    assert!(
        text.contains(
            "#### comment-c1-r1\n\ntester <t@example.com>, 2026-08-05T02:00:00Z\n\nreply body"
        ),
        "the reply renders in the canonical block: {text}"
    );
    let reparsed = issue::parse_issue(&path.display().to_string(), &text).unwrap();
    assert_eq!(
        issue::render_issue(&reparsed),
        text,
        "the materialized file is a render fixed point"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// write path on archived records: closed → re-append; active → materialize
// ---------------------------------------------------------------------------

#[test]
fn subtask_set_on_archived_closed_reappends_record() {
    let vault = temp_vault("subtask-archived");
    let closed = create_and_close(&vault, "Subtask me");

    // The exact pipeline `issue subtask set` uses on an archived issue:
    // read via archive, mutate, write (re-append while closed).
    let mut issue = issue::read_issue(&vault, &closed.id).unwrap();
    let change = subtask::set_subtask(&mut issue, 1, true, None, "2026-08-04T11:00:00Z", None)
        .expect("set_subtask should create the section");
    assert!(change.created, "first set creates the ## Subtasks section");
    issue::write_issue(&vault, &issue).unwrap();

    // Still archived: no markdown file, exactly one effective record.
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "closed write must stay archived"
    );
    let records = archive::closed_effective_records(&vault).unwrap();
    assert_eq!(records.len(), 1, "last-line-wins: one effective record");
    assert_eq!(records[0].id, closed.id);
    assert!(
        records[0].body.contains("## Subtasks"),
        "the subtask mutation must be in the re-appended record"
    );

    // Reads resolve the newest record.
    let read_back = issue::read_issue(&vault, &closed.id).unwrap();
    assert!(read_back.body.contains("## Subtasks"));
}

#[test]
fn update_archived_closed_reappends_record() {
    let vault = temp_vault("update-closed");
    let closed = create_and_close(&vault, "Label me");

    // `issue update` on an archived closed issue: read via archive, mutate,
    // write — status stays closed, so the record re-appends (last wins).
    let mut issue = issue::read_issue(&vault, &closed.id).unwrap();
    issue.add_label("ceru", "2026-08-04T11:00:00Z").unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    assert!(
        markdown_issue_files(&vault).is_empty(),
        "a closed write must not materialize"
    );
    let records = archive::closed_effective_records(&vault).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].labels, vec!["ceru"]);
    let read_back = issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(read_back.labels, vec!["ceru"]);
}

#[test]
fn update_archived_to_active_materializes_to_status_subdir() {
    let vault = temp_vault("update-active");
    let closed = create_and_close(&vault, "Update me");

    // `issue update --reopen --status in_progress` on an archived issue.
    let mut issue = issue::read_issue(&vault, &closed.id).unwrap();
    issue.reopen("2026-08-04T11:00:00Z").unwrap();
    issue
        .set_status(IssueStatus::InProgress, "2026-08-04T11:00:00Z")
        .unwrap();
    let path = issue::write_issue(&vault, &issue).unwrap();

    let expected = vault
        .issues_dir()
        .join("in_progress")
        .join(format!("{}-{}.md", closed.id, closed.slug));
    assert_eq!(
        path, expected,
        "active status must materialize to its subdir"
    );
    assert!(path.is_file());
    // Markdown wins over the stale archive record on read.
    let read_back = issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::InProgress);
    // History carries the reopen and the status change.
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h.contains("closed -> open"))
    );
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h.contains("open -> in_progress"))
    );
}

// ---------------------------------------------------------------------------
// close-back-to-archive: an edited (materialized) issue closes again
// ---------------------------------------------------------------------------

#[test]
fn edited_issue_closes_back_to_archive() {
    let vault = temp_vault("edit-close-roundtrip");
    let closed = create_and_close(&vault, "Round trip");

    // Materialize (as `issue edit` does), reopen, then close again: the
    // file disappears and a fresh record appends — the archive stays
    // append-only and last-line-wins.
    let issue = issue::read_issue(&vault, &closed.id).unwrap();
    issue::materialize_issue(&vault, &issue).unwrap();
    let mut again = issue::read_issue(&vault, &closed.id).unwrap();
    again.reopen("2026-08-04T11:30:00Z").unwrap();
    again
        .close("re-closed", "2026-08-04T12:00:00Z", false)
        .unwrap();
    issue::write_issue(&vault, &again).unwrap();

    assert!(
        markdown_issue_files(&vault).is_empty(),
        "re-close must compact back to the archive"
    );
    let records = archive::closed_effective_records(&vault).unwrap();
    assert_eq!(records.len(), 1, "last-line-wins: the re-close supersedes");
    assert!(
        records[0].history.iter().any(|h| h.contains("re-closed")),
        "the newest record must carry the re-close history"
    );
}

// ---------------------------------------------------------------------------
// hydration policy: archive.hydrate_statuses decides which
// statuses may materialize to a file on edit. Default: every status the
// machine can hold.
// ---------------------------------------------------------------------------

/// Replace the vault's nask.yaml with a minimal config plus the given
/// `archive:` block (init writes an `archive:` block itself, so
/// appending would duplicate the key).
fn set_archive_config(vault: &Vault, archive_block: &str) {
    let path = vault.root.join(".nask").join("nask.yaml");
    let base = "version: \"1\"\nprefix: NASK\nstatus_fsm: true\nstatus_custom: review,needs_changes,fix,re_review,integrate\nstatus_sequence: open,in_progress,review,fix,re_review,integrate,closed\nstatus_exit_rules: 'review:fix,needs_changes,integrate,blocked,deferred;needs_changes:fix,in_progress,blocked;fix:review,re_review,blocked;re_review:integrate,needs_changes,blocked;integrate:closed,open,blocked;blocked:open,in_progress,review,deferred'\n";
    fs::write(&path, format!("{base}\n{archive_block}\n")).unwrap();
}

#[test]
fn hydrate_policy_restricts_materialize_on_edit() {
    let vault = temp_vault("hydrate-policy");
    set_archive_config(&vault, "archive:\n  hydrate_statuses: [open]\n");
    let closed = create_and_close(&vault, "Hydrate me");

    // closed ∉ [open]: materialization (the edit pre-step) is denied
    // loudly — the policy is config, not code.
    let issue = issue::read_issue(&vault, &closed.id).unwrap();
    assert!(matches!(
        issue::materialize_issue(&vault, &issue),
        Err(issue::IssueError::Hydration(message))
            if message.contains("archive.hydrate_statuses")
    ));
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "a denied hydration must not write a file"
    );

    // Widen the policy: closed is hydratable again and materialization
    // works (the read still resolves via the archive).
    set_archive_config(&vault, "archive:\n  hydrate_statuses: [closed, deferred]\n");
    let issue = issue::read_issue(&vault, &closed.id).unwrap();
    let path = issue::materialize_issue(&vault, &issue).unwrap();
    assert!(path.is_file(), "listed statuses hydrate on edit");
    fs::remove_dir_all(&vault.root).ok();
}
