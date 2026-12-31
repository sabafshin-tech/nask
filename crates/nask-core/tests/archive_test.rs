// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! JSONL append-archive tests: compaction on close, the retired-key
//! refusals, the no-eviction invariants, trash compaction, archive
//! reads, doctor findings, config parsing, and canonical-line hash
//! round-trips.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::archive::{
    self, ArchiveConfig, ArchiveFindingKind, ArchiveFormat, ArchiveLineKind, ArchiveListFilter,
    ArchiveScope, ArchiveVerifyFindingKind, HydrateOptions,
};
use nask_core::issue::{IssueError, IssueStatus, Priority};
use nask_core::vault::Vault;
use std::fs;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread::JoinHandle;

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-archive-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    nask_core::test_support::set_vault_author(&dir, "archive-tester")
        .expect("pin the scratch vault author");
    vault
}

/// Replace the vault's nask.yaml with a minimal config plus the given
/// `archive:` block (the vault is re-initialized from scratch;
/// `Vault::init` writes an `archive:` block itself, so appending would
/// duplicate the key).
fn set_archive_config(vault: &Vault, archive_block: &str) {
    let path = vault.root.join(".nask").join("nask.yaml");
    let base = "version: \"1\"\nprefix: NASK\nstatus_fsm: true\nstatus_custom: review,needs_changes,fix,re_review,integrate\nstatus_sequence: open,in_progress,review,fix,re_review,integrate,closed\nstatus_exit_rules: 'review:fix,needs_changes,integrate,blocked,deferred;needs_changes:fix,in_progress,blocked;fix:review,re_review,blocked;re_review:integrate,needs_changes,blocked;integrate:closed,open,blocked;blocked:open,in_progress,review,deferred'\n";
    fs::write(&path, format!("{base}\n{archive_block}\n")).unwrap();
}

fn archive_text(vault: &Vault, file: &str) -> String {
    fs::read_to_string(vault.issues_dir().join(".archive").join(file)).unwrap()
}

fn archive_path(vault: &Vault, file: &str) -> std::path::PathBuf {
    vault.issues_dir().join(".archive").join(file)
}

/// Create an issue, close it, and write it (the canonical close flow the
/// CLI uses: `read → close → write_issue`, with compaction inside
/// `write_issue`).
fn create_and_close(vault: &Vault, title: &str, reason: &str) -> nask_core::issue::Issue {
    let mut issue = nask_core::issue::create_issue(vault, title, Some("body text")).unwrap();
    issue
        .close(reason, "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(vault, &issue).unwrap();
    issue
}

/// The keyed-lock helper keeps lock file names byte-identical: a live
/// delete leaves the per-issue (`issue:{id}`) and per-trash-archive
/// (`path:{abs path}`) digests under `.nask/locks/`.
#[test]
fn keyed_lock_files_keep_their_digest_names() {
    use nask_core::edit_batch::version_for;

    let vault = temp_vault("lock-keys");
    let issue = nask_core::issue::create_issue(&vault, "Lock keys", Some("body")).unwrap();
    // The checked delete holds the per-issue flock across its RMW, then
    // appends under the per-archive-path flock — both keyed lock files
    // must keep their names.
    nask_core::issue::delete_issue_checked(&vault, &issue.id, &issue.version()).unwrap();

    let locks = vault.root.join(".nask").join("locks");
    let issue_lock = locks.join(format!(
        "{}.lock",
        version_for(&format!("issue:{}", issue.id))
    ));
    assert!(
        issue_lock.is_file(),
        "the per-issue lock file keeps its keyed name: {issue_lock:?}"
    );
    let trash = archive::trash_archive_path(&vault);
    let trash_lock = locks.join(format!(
        "{}.lock",
        version_for(&format!("path:{}", trash.display()))
    ));
    assert!(
        trash_lock.is_file(),
        "the per-archive lock file keeps its keyed name: {trash_lock:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// close → archived: file removed, one JSONL line appended, content preserved
// ---------------------------------------------------------------------------

#[test]
fn close_compacts_to_archive_and_preserves_content() {
    let vault = temp_vault("close");
    let issue = create_and_close(&vault, "Ship it", "resolved upstream");

    let markdown = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(!markdown.exists(), "closed markdown must be archived away");

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 1, "one archive line per close");
    assert!(text.ends_with('\n'), "each record ends with a newline");

    let read_back = nask_core::issue::read_issue(&vault, &issue.id).expect("archived read");
    assert_eq!(read_back.id, issue.id);
    assert_eq!(read_back.title, "Ship it");
    assert_eq!(read_back.body, "body text");
    assert_eq!(read_back.status, IssueStatus::Closed);
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h.ends_with("closed: resolved upstream")),
        "history must survive archiving: {:?}",
        read_back.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn close_reason_round_trips_after_archive_materialization() {
    let vault = temp_vault("close-materialize-reason");
    let issue = create_and_close(&vault, "Materialize close reason", "resolved upstream");

    assert!(nask_core::issue::find_issue_path(&vault, &issue.id).is_err());
    let archived = nask_core::issue::read_issue(&vault, &issue.id).expect("archived read");
    assert_eq!(
        archived.history.last().unwrap(),
        "2026-08-04T10:00:00Z closed: resolved upstream"
    );

    let materialized =
        nask_core::issue::materialize_issue(&vault, &archived).expect("materialize archived issue");
    assert!(materialized.is_file());
    assert!(nask_core::issue::find_issue_path(&vault, &issue.id).is_ok());

    let read_back =
        nask_core::issue::read_issue(&vault, &issue.id).expect("read materialized issue");
    assert_eq!(read_back.history, issue.history);
    assert_eq!(
        read_back.history.last().unwrap(),
        "2026-08-04T10:00:00Z closed: resolved upstream"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn close_archives_to_issues_closed_subdirectory_path() {
    let vault = temp_vault("close-path");
    let issue = create_and_close(&vault, "Path check", "done");
    assert!(
        archive_path(&vault, "closed.jsonl").is_file(),
        "closed.jsonl must live at issues/.archive/closed.jsonl"
    );
    assert!(!archive_path(&vault, "trash.jsonl").exists());
    assert_eq!(issue.status, IssueStatus::Closed);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// reopen: a closed issue read from the archive materializes back to markdown
// ---------------------------------------------------------------------------

#[test]
fn reopen_materializes_archived_issue_back_to_markdown() {
    let vault = temp_vault("reopen");
    let issue = create_and_close(&vault, "Reopen me", "done for now");

    let mut archived = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(archived.status, IssueStatus::Closed);
    archived.reopen("2026-08-04T11:00:00Z").unwrap();
    nask_core::issue::write_issue(&vault, &archived).unwrap();

    let path = vault
        .issues_dir()
        .join("open")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(path.is_file(), "reopen must materialize the markdown file");
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Open);
    assert_eq!(read_back.title, "Reopen me");
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h == "2026-08-04T11:00:00Z status: closed -> open"),
        "reopen history entry must survive: {:?}",
        read_back.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// over-cap vaults: a close never evicts a markdown issue
// ---------------------------------------------------------------------------

/// A `closed` markdown issue written directly — the over-cap corpus is
/// seeded without the create/write cycle so the fixture stays cheap.
fn seeded_closed_issue(vault: &Vault, index: usize) -> nask_core::issue::Issue {
    let issue = nask_core::issue::Issue {
        id: format!("NASK-s{index:05}"),
        title: format!("Seeded {index}"),
        r#type: "task".to_string(),
        parent: None,
        project: None,
        status: IssueStatus::Closed,
        priority: Priority::PriorityUnassigned,
        labels: Vec::new(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        body: "seeded body".to_string(),
        history: vec!["2026-01-01T00:00:00Z closed: migrated".to_string()],
        subtasks: Vec::new(),
        related_issues: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        comments: Vec::new(),
        slug: format!("seeded-{index}"),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    };
    let dir = vault.issues_dir().join("closed");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{}-{}.md", issue.id, issue.slug)),
        nask_core::issue::render_issue(&issue),
    )
    .unwrap();
    issue
}

/// The over-cap close: 1200 markdown issues, one close, and the working
/// tree changes by exactly that close. Nothing is evicted and no archive
/// record is written beyond the closing issue's own.
#[test]
fn over_cap_markdown_vault_closes_without_evicting() {
    let vault = temp_vault("over-cap");
    let seeded: Vec<nask_core::issue::Issue> = (0..1200)
        .map(|index| seeded_closed_issue(&vault, index))
        .collect();
    let seeded_text: Vec<String> = seeded
        .iter()
        .map(|issue| {
            fs::read_to_string(
                vault
                    .issues_dir()
                    .join("closed")
                    .join(format!("{}-{}.md", issue.id, issue.slug)),
            )
            .unwrap()
        })
        .collect();
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.issues_dir())
            .unwrap()
            .len(),
        1200,
        "the fixture starts over any retired markdown cap"
    );

    // The close: the only write this vault sees after the fixture.
    let mut closer = nask_core::issue::create_issue(&vault, "Closer", None).unwrap();
    closer.close("done", "2026-08-04T12:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &closer).unwrap();

    // Every seeded markdown file survives, byte-identical.
    for (issue, before) in seeded.iter().zip(&seeded_text) {
        let path = vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", issue.id, issue.slug));
        assert!(
            path.is_file(),
            "the close must not evict {}: {path:?}",
            issue.id
        );
        assert_eq!(
            &fs::read_to_string(&path).unwrap(),
            before,
            "an untouched issue must not be rewritten"
        );
    }
    // Every id still resolves — nothing left the corpus.
    for issue in &seeded {
        let read_back = nask_core::issue::read_issue(&vault, &issue.id)
            .unwrap_or_else(|error| panic!("{} must stay resolvable: {error}", issue.id));
        assert_eq!(read_back.status, IssueStatus::Closed);
    }
    // Exactly one archive write: the closing issue's record.
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(
        text.lines().count(),
        1,
        "the close writes one record and eviction writes none: {text}"
    );
    assert!(text.contains(&closer.id), "{text}");
    // No trash, no sealed segment, no stray archive file.
    assert!(
        !vault
            .issues_dir()
            .join(".archive")
            .join("trash.jsonl")
            .exists()
    );
    let archive_files: Vec<String> = fs::read_dir(vault.issues_dir().join(".archive"))
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        archive_files,
        vec!["closed.jsonl".to_string()],
        "{archive_files:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// trash compaction: delete appends to trash.jsonl and removes the file
// ---------------------------------------------------------------------------

#[test]
fn delete_compacts_issue_to_trash_archive() {
    let vault = temp_vault("trash");
    let issue = nask_core::issue::create_issue(&vault, "Trash me", None).unwrap();

    let target = nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    assert!(
        target.ends_with("trash.jsonl"),
        "target: {}",
        target.display()
    );
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists(),
        "deleted markdown must be removed"
    );
    let text = archive_text(&vault, "trash.jsonl");
    assert_eq!(text.lines().count(), 1, "one trash line per delete");

    // Trash records stay readable (recoverable), but re-delete is NotFound.
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.id, issue.id);
    assert_eq!(read_back.title, "Trash me");
    assert!(matches!(
        nask_core::issue::delete_issue(&vault, &issue.id),
        Err(IssueError::NotFound(_))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deleting_an_archived_closed_issue_appends_to_trash() {
    let vault = temp_vault("trash-closed");
    let issue = create_and_close(&vault, "Close then delete", "obsolete");

    let target = nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    assert!(
        target.ends_with("trash.jsonl"),
        "target: {}",
        target.display()
    );
    let trash = archive_text(&vault, "trash.jsonl");
    assert_eq!(trash.lines().count(), 1, "one trash line");
    assert_eq!(archive_text(&vault, "closed.jsonl").lines().count(), 1);

    // The trash record is the most recent event and wins resolution.
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.title, "Close then delete");
    assert_eq!(read_back.status, IssueStatus::Closed);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// trash read + record removal
// ---------------------------------------------------------------------------

#[test]
fn read_trashed_surfaces_only_trash_records() {
    let vault = temp_vault("read-trashed");
    // A live-then-deleted issue IS trash-readable.
    let live = nask_core::issue::create_issue(&vault, "Trash then read", None).unwrap();
    nask_core::issue::delete_issue(&vault, &live.id).unwrap();
    let trashed = archive::read_trashed(&vault, &live.id)
        .unwrap()
        .expect("trash record");
    assert_eq!(trashed.title, "Trash then read");

    // A plain CLOSED archive record (never deleted) is NOT trash-readable.
    let closed = create_and_close(&vault, "Closed only", "done");
    assert!(
        archive::read_trashed(&vault, &closed.id).unwrap().is_none(),
        "a closed-archive-only issue must not resolve from trash"
    );
    // But read_archived still sees it (closed archive).
    assert!(
        archive::read_archived(&vault, &closed.id)
            .unwrap()
            .is_some()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn remove_trash_record_prunes_only_the_named_id() {
    let vault = temp_vault("remove-trash-record");
    let first = nask_core::issue::create_issue(&vault, "First", None).unwrap();
    nask_core::issue::delete_issue(&vault, &first.id).unwrap();
    let second = nask_core::issue::create_issue(&vault, "Second", None).unwrap();
    nask_core::issue::delete_issue(&vault, &second.id).unwrap();
    assert_eq!(archive_text(&vault, "trash.jsonl").lines().count(), 2);

    archive::remove_trash_record(&vault, &first.id).unwrap();
    assert!(
        archive::read_trashed(&vault, &first.id).unwrap().is_none(),
        "the removed id is gone from trash"
    );
    assert!(
        archive::read_trashed(&vault, &second.id).unwrap().is_some(),
        "the other id survives"
    );
    let text = archive_text(&vault, "trash.jsonl");
    assert_eq!(text.lines().count(), 1, "one record remains: {text}");
    assert!(
        text.contains(&second.id),
        "the surviving record is the other id: {text}"
    );
    assert!(!text.contains(&first.id), "the pruned id is absent: {text}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// checked trash prune: the restore RMW must never silently
// prune a CONCURRENT re-trash's record — only the record that matches the
// resurrected state is removed, under the per-trash-log flock.
// ---------------------------------------------------------------------------

#[test]
fn remove_trash_record_checked_prunes_when_the_effective_record_matches() {
    let vault = temp_vault("checked-prune-ok");
    let issue = nask_core::issue::create_issue(&vault, "Checked prune", None).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    let record = archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record");

    archive::remove_trash_record_checked(&vault, &record).unwrap();
    assert!(
        archive::read_trashed(&vault, &issue.id).unwrap().is_none(),
        "the matching record is pruned"
    );
    // Already-pruned is a no-op (another restore already removed it).
    archive::remove_trash_record_checked(&vault, &record).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn remove_trash_record_checked_refuses_a_newer_retrash_record() {
    let vault = temp_vault("checked-prune-race");
    let issue = nask_core::issue::create_issue(&vault, "Race prune", None).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    let first = archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record");

    // Simulate a concurrent re-trash: append a NEWER snapshot for the
    // same id (a fresh delete of a modified state), which becomes the
    // effective record a later restore must NOT prune.
    let mut newer = first.clone();
    newer.set_priority(Priority::Low, "2026-09-08T00:00:00Z");
    nask_core::archive::compact_to_trash(&vault, &newer).unwrap();

    let err = archive::remove_trash_record_checked(&vault, &first).unwrap_err();
    assert!(
        matches!(err, archive::ArchiveError::StaleVersion { .. }),
        "a changed effective record is a loud refusal: {err:?}"
    );
    // The newer (and older) records survive — the re-trash is not undone.
    assert!(
        archive::read_trashed(&vault, &issue.id).unwrap().is_some(),
        "the re-trash record survives a refused prune"
    );
    let effective = archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("effective");
    assert_eq!(
        effective.priority,
        Priority::Low,
        "the new record is the surviving state"
    );
    // Pruning with the CURRENT effective record succeeds.
    archive::remove_trash_record_checked(&vault, &effective).unwrap();
    assert!(
        archive::read_trashed(&vault, &issue.id).unwrap().is_none(),
        "pruning the current effective record works"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doctor/lint: corrupt lines are flagged (no repair exists)
// ---------------------------------------------------------------------------

#[test]
fn archive_findings_flag_corrupt_lines() {
    let vault = temp_vault("corrupt");
    let issue = create_and_close(&vault, "Healthy", "done");

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(archive_path(&vault, "closed.jsonl"))
        .unwrap();
    writeln!(file, "this is not json").unwrap();
    drop(file);

    let findings = archive::archive_findings(&vault).unwrap();
    let corrupt: Vec<_> = findings
        .iter()
        .filter(|f| f.kind == ArchiveFindingKind::InvalidRecord)
        .collect();
    assert_eq!(corrupt.len(), 1, "findings: {findings:?}");
    assert_eq!(
        corrupt[0].line, 2,
        "corrupt line is reported by line number"
    );
    assert!(corrupt[0].detail.contains("invalid archive record"));

    // A corrupt line must not break reads of healthy records.
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.title, "Healthy");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// walks: markdown_files skips .archive; index build stays clean
// ---------------------------------------------------------------------------

#[test]
fn markdown_files_skips_the_archive_directory() {
    let vault = temp_vault("walk");
    create_and_close(&vault, "Walk me", "done");
    assert!(archive_path(&vault, "closed.jsonl").is_file());

    let files = nask_core::index::markdown_files(&vault, &vault.issues_dir()).unwrap();
    assert!(
        files
            .iter()
            .all(|p| !p.to_string_lossy().contains(".archive")),
        "markdown walk must skip .archive: {files:?}"
    );
    assert!(
        !files.iter().any(|p| p.ends_with(".ndjson")),
        "ndjson lines are not markdown files"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// canonical-line hash: sha256 of the canonical JSON line, appended as the
// record's content_hash marker (write-side-only)
// ---------------------------------------------------------------------------

#[test]
fn canonical_line_hash_round_trips_through_the_archive() {
    let vault = temp_vault("hash");
    let issue = create_and_close(&vault, "Hash me", "done");

    let line = archive_text(&vault, "closed.jsonl");
    let parsed = archive::parse_archive_line(
        &archive_path(&vault, "closed.jsonl").display().to_string(),
        1,
        line.trim(),
    )
    .unwrap();
    assert_eq!(parsed.id, issue.id);
    // The Issue struct does not carry content_hash (md files are
    // hash-free); the marker lives in the raw line: its value is the
    // sha256 of the canonical snapshot line (the record without the
    // marker, kind discriminator included).
    let json: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        json["content_hash"].as_str().unwrap(),
        nask_core::archive::content_hash(&archive::canonical_snapshot_line(&parsed)),
        "stored marker must match the canonical line hash"
    );
    let canonical = archive::canonical_line(&parsed);
    assert!(
        !canonical.contains("content_hash"),
        "the canonical line carries no marker: {canonical}"
    );
    // The line itself is valid JSON carrying every issue field.
    assert_eq!(json["title"], "Hash me");
    assert_eq!(json["status"], "closed");
    assert_eq!(json["body"], "body text");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn content_hash_is_stable_sha256() {
    let h = nask_core::archive::content_hash("hello world");
    assert_eq!(nask_core::archive::content_hash("hello world"), h);
    assert_ne!(nask_core::archive::content_hash("hello worl"), h);
    assert_ne!(nask_core::archive::content_hash("hello worlds"), h);
    assert!(h.starts_with("sha256:"));
    assert_eq!(h.len(), "sha256:".len() + 64);
    assert!(h["sha256:".len()..].chars().all(|c| c.is_ascii_hexdigit()));
}

// ---------------------------------------------------------------------------
// resolution: markdown wins over stale archive records; last line wins
// ---------------------------------------------------------------------------

#[test]
fn markdown_wins_over_a_stale_archive_record() {
    let vault = temp_vault("stale");
    create_and_close(&vault, "Archived title", "done");

    let text = archive_text(&vault, "closed.jsonl");
    let id = serde_json::from_str::<serde_json::Value>(text.trim()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let read = nask_core::issue::read_issue(&vault, &id).unwrap();

    // Simulate a hand-reopened issue: markdown with the same id, fresh title.
    let mut fresh = read.clone();
    fresh.title = "Reopened by hand".to_string();
    fresh.status = IssueStatus::Open;
    nask_core::issue::write_issue(&vault, &fresh).unwrap();

    let read_back = nask_core::issue::read_issue(&vault, &read.id).unwrap();
    assert_eq!(
        read_back.title, "Reopened by hand",
        "markdown wins over the archive"
    );
    assert_eq!(read_back.status, IssueStatus::Open);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn reclosed_issue_resolves_to_the_latest_archive_line() {
    let vault = temp_vault("reclose");
    let issue = create_and_close(&vault, "First title", "done");

    let mut reopened = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    reopened.reopen("2026-08-04T12:00:00Z").unwrap();
    reopened.title = "Second title".to_string();
    reopened
        .close("done again", "2026-08-04T13:00:00Z", false)
        .unwrap();
    nask_core::issue::write_issue(&vault, &reopened).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "re-close appends a second line");
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.title, "Second title", "last line wins");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// write path: writing an archived closed issue re-appends and stays archived
// ---------------------------------------------------------------------------

#[test]
fn writing_an_archived_closed_issue_reappends_and_stays_archived() {
    let vault = temp_vault("rewrite");
    let issue = create_and_close(&vault, "Label me", "done");

    let mut archived = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    archived
        .add_label("urgent", "2026-08-04T12:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &archived).unwrap();

    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists(),
        "closed issues never stay markdown"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "mutation appends a new record");
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert!(read_back.labels.contains(&"urgent".to_string()));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// config: defaults, explicit values, loud unknown-key errors
// ---------------------------------------------------------------------------

#[test]
fn archive_config_defaults_and_strict_parsing() {
    // A keyless vault runs the simple machine, so its archive defaults are
    // DERIVED from it — never a static FSM block.
    let defaults = ArchiveConfig::load_from_config("version: \"1\"\nprefix: NASK\n").unwrap();
    assert_eq!(defaults.format, ArchiveFormat::Jsonl);
    assert_eq!(defaults.archive_statuses, vec![IssueStatus::Closed]);
    assert_eq!(
        defaults.hydrate_statuses,
        vec![
            IssueStatus::Open,
            IssueStatus::InProgress,
            IssueStatus::Blocked,
            IssueStatus::Deferred,
            IssueStatus::Closed,
        ]
    );
    let explicit = ArchiveConfig::load_from_config(
        "archive:\n  format: jsonl\n  archive_statuses: [closed]\n  hydrate_statuses: [closed]\n",
    )
    .unwrap();
    assert_eq!(explicit.format, ArchiveFormat::Jsonl);
    assert_eq!(explicit.archive_statuses, vec![IssueStatus::Closed]);
    assert_eq!(explicit.hydrate_statuses, vec![IssueStatus::Closed]);

    // Unknown keys and malformed values fail loudly (config strictness).
    assert!(ArchiveConfig::load_from_config("archive:\n  bogus: 1\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive:\n  format: csv\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive:\n  archive_statuses: [nope]\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive:\n  hydrate_statuses: [nope]\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive: not-a-mapping\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive:\n").is_err());
}

#[test]
fn archive_defaults_derive_from_the_active_machine() {
    // The full FSM derivation reproduces the static lists EXACTLY
    // (`ArchiveConfig::default()`) — a byte-parity anchor.
    let fsm_yaml = format!(
        "version: \"1\"\nprefix: NASK\n{}",
        nask_core::workflow::fsm_status_config_text()
    );
    let fsm = ArchiveConfig::load_from_config(&fsm_yaml).unwrap();
    assert_eq!(
        fsm,
        ArchiveConfig::default(),
        "the FSM derivation must equal the static block"
    );

    // A free-form machine can hold every status, so every status hydrates.
    let free = ArchiveConfig::load_from_config("version: \"1\"\nprefix: NASK\nstatus_fsm: false\n")
        .unwrap();
    assert_eq!(free.hydrate_statuses.len(), 10);

    // A PARTIAL explicit block wins on the keys it sets and keeps the
    // derived defaults for the keys it omits.
    let partial =
        ArchiveConfig::load_from_config("archive:\n  archive_statuses: [deferred]\n").unwrap();
    assert_eq!(partial.archive_statuses, vec![IssueStatus::Deferred]);
    assert_eq!(
        partial.hydrate_statuses,
        vec![
            IssueStatus::Open,
            IssueStatus::InProgress,
            IssueStatus::Blocked,
            IssueStatus::Deferred,
            IssueStatus::Closed,
        ],
        "unset keys keep the derived default"
    );
}

#[test]
fn archive_config_parses_the_compaction_key() {
    // `compact_dirty_ratio` (the auto trigger, OFF by default) is the
    // surviving archive policy key.
    let defaults = ArchiveConfig::load_from_config("version: \"1\"\nprefix: NASK\n").unwrap();
    assert_eq!(
        defaults.compact_dirty_ratio, None,
        "auto dirty-ratio compaction is OFF until a measured need (RO-2)"
    );

    let configured =
        ArchiveConfig::load_from_config("archive:\n  compact_dirty_ratio: 0.5\n").unwrap();
    assert_eq!(configured.compact_dirty_ratio, Some(0.5));

    // Strictness: malformed values fail loudly.
    assert!(ArchiveConfig::load_from_config("archive:\n  compact_dirty_ratio: 1.5\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive:\n  compact_dirty_ratio: 0\n").is_err());
    assert!(ArchiveConfig::load_from_config("archive:\n  compact_dirty_ratio: nope\n").is_err());
}

fn delta_fn(action: &archive::DeltaAction, id: &str, at: &str) -> String {
    archive::delta_line(id, at, action).unwrap()
}

// ---------------------------------------------------------------------------
// retired keys: the eviction and retention capabilities are gone
// ---------------------------------------------------------------------------

/// Every retired key's message: names the key, says it is retired, says
/// what bounds the archive, and names the sanctioned repair — without
/// naming a key this tree rejects.
fn assert_retired_key_route(err: &archive::ArchiveError, key: &str) {
    let message = err.to_string();
    assert!(message.contains(key), "must name {key}: {message}");
    assert!(
        message.contains("is retired"),
        "must say it is retired: {message}"
    );
    assert!(
        message.contains("archive.segment.max_bytes") && message.contains("5242880"),
        "must name the live bound that replaced it, with its default: {message}"
    );
    assert!(
        message.contains("set it to 0"),
        "must name the supported disabled form: {message}"
    );
    assert!(
        message.contains("nask vault doctor fix --only archive"),
        "must name the repair: {message}"
    );
    assert!(
        message.contains("Nothing was deleted"),
        "must reassure that the upgrade deleted nothing: {message}"
    );
}

#[test]
fn retired_hard_limit_is_a_config_error_with_the_route() {
    let err = ArchiveConfig::load_from_config("archive:\n  hard_limit: 1000\n")
        .expect_err("the retired markdown-count cap must refuse the config");
    assert_retired_key_route(&err, "archive.hard_limit");
}

#[test]
fn retired_protected_statuses_is_a_config_error_with_the_route() {
    let err = ArchiveConfig::load_from_config("archive:\n  protected_statuses: [open]\n")
        .expect_err("the retired eviction-protection list must refuse the config");
    assert_retired_key_route(&err, "archive.protected_statuses");
}

#[test]
fn retired_retention_keys_are_config_errors_with_the_route() {
    for yaml in [
        "archive:\n  retention:\n    max_lines: 1000\n",
        "archive:\n  retention:\n    max_age_days: 90\n",
        "archive:\n  retention: {}\n",
        "archive:\n  retention:\n",
    ] {
        let err = ArchiveConfig::load_from_config(yaml)
            .expect_err("a retired retention key must refuse the config");
        assert_retired_key_route(&err, "archive.retention");
        assert!(
            err.to_string().contains("deleted"),
            "the retention route explains that no configuration deletes a record: {err}"
        );
    }
}

// ---------------------------------------------------------------------------
// id-keyed log compaction. Compaction keeps the
// LAST snapshot per id and every delta after it (dropping superseded
// records), preserves the append-log line order (the fold is order-
// sensitive), and rewrites the whole file through the validated temp+rename
// path under the per-archive-path flock. Compaction never drops an
// effective record.
// ---------------------------------------------------------------------------

#[test]
fn compaction_keeps_the_last_snapshot_and_post_deltas_drops_superseded_records() {
    let vault = temp_vault("compact-chop");
    let issue = create_and_close(&vault, "Chop base", "closed");
    let id = issue.id.clone();

    let s1 = archive::archive_line(&issue).unwrap();
    let d1 = delta_fn(
        &archive::DeltaAction::CommentAdd {
            body: "superseded".to_string(),
            author: "a".to_string(),
            reply_to: None,
        },
        &id,
        "2026-08-05T01:00:00Z",
    );
    // A later re-snapshot resets the chain (the base `issue` has no later
    // uses, so it is moved).
    let mut resnapped = issue;
    resnapped.labels.push("post".to_string());
    let s2 = archive::archive_line(&resnapped).unwrap();
    let d_after = delta_fn(
        &archive::DeltaAction::HistoryAppend {
            text: "note: kept".to_string(),
        },
        &id,
        "2026-08-05T02:00:00Z",
    );
    // A second id with a single snapshot + delta.
    let other = create_and_close(&vault, "Other", "closed");
    let s3 = archive::archive_line(&other).unwrap();
    let d3 = delta_fn(
        &archive::DeltaAction::CommentAdd {
            body: "other note".to_string(),
            author: "b".to_string(),
            reply_to: None,
        },
        &other.id,
        "2026-08-05T03:00:00Z",
    );
    write_archive_lines(&vault, "closed.jsonl", &[s1, d1, s2, d_after, s3, d3]);

    let before = archive::dirty_ratio_in_log(&global_closed_log(&vault)).unwrap();
    // 3 deltas + 1 superseded snapshot (s1, before the re-snapshot) over
    // 6 lines = 4/6 dirty.
    assert!((before - (2.0 / 3.0)).abs() < 1e-9, "dirty ratio: {before}");

    let reports = compact_global_log(&vault);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].before_lines, 6);
    assert_eq!(reports[0].after_lines, 4, "{reports:?}");

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 4, "{text}");
    // The retained lines are the re-snapshot + post delta for the first id
    // and the snapshot + delta for the second — earlier records dropped.
    assert!(text.contains("post"), "{text}");
    assert!(
        !text.contains("superseded"),
        "superseded records must drop: {text}"
    );
    assert!(text.contains("other note"), "{text}");

    // Effective records are byte-identical after compaction.
    let folded_a = archive::read_archived(&vault, &id).unwrap().unwrap();
    assert!(folded_a.labels.iter().any(|l| l == "post"), "{folded_a:?}");
    assert!(
        folded_a.history.iter().any(|h| h.ends_with("note: kept")),
        "{folded_a:?}"
    );
    assert!(
        !folded_a.comments.iter().any(|c| c.body == "superseded"),
        "{folded_a:?}"
    );
    let folded_b = archive::read_archived(&vault, &other.id).unwrap().unwrap();
    assert!(
        folded_b.comments.iter().any(|c| c.body == "other note"),
        "{folded_b:?}"
    );

    // No temp files may remain (validated temp+rename path).
    let leftover = std::fs::read_dir(vault.issues_dir().join(".archive"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains("nask-archive"))
        .count();
    assert_eq!(leftover, 0, "no temp files after compaction");
    // Cleaning pass: the archive_findings stay clean.
    assert_eq!(
        archive::archive_findings(&vault).unwrap(),
        [] as [nask_core::archive::ArchiveFinding; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn compaction_rejects_corrupt_pre_existing_line_loudly() {
    // The rewrite path keeps the validated-JSONL contract: a corrupt line
    // is a loud error, never laundered away by a compaction.
    let vault = temp_vault("compact-corrupt");
    let issue = create_and_close(&vault, "Corrupt me", "closed");
    let base = archive::archive_line(&issue).unwrap();
    write_archive_lines(&vault, "closed.jsonl", &[base]);
    let path = archive_path(&vault, "closed.jsonl");
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"{not json\n").unwrap();
    drop(file);

    let err = archive::compact_closed_log(&vault, &global_closed_log(&vault))
        .expect_err("corrupt line must reject compaction");
    let rendered = err.to_string();
    assert!(rendered.contains("invalid archive record"), "{rendered}");
    assert!(
        rendered.contains("issues/.archive/closed.jsonl"),
        "the log path is vault-relative: {rendered}"
    );
    assert!(
        !rendered.contains(&vault.root.display().to_string()),
        "the log path names no absolute root: {rendered}"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert!(text.contains("{not json"), "no silent corruption cleanup");
    fs::remove_dir_all(&vault.root).ok();
}

/// The effective record set of the closed archive: every id folds to a
/// canonical line, and the set is what compaction and sealing must never
/// change.
fn effective_record_set(vault: &Vault) -> std::collections::BTreeMap<String, String> {
    archive::closed_effective_records(vault)
        .unwrap()
        .iter()
        .map(|issue| (issue.id.clone(), archive::archive_line(issue).unwrap()))
        .collect()
}

/// The fold-preservation invariant: compaction drops superseded lines and
/// never an effective record. The fixture carries superseded snapshots,
/// post-snapshot deltas, a pre-snapshot orphan delta, and an id whose
/// chain spans a sealed segment (its snapshot) and the current file (its
/// deltas) — the chop keeps a chain with no snapshot anywhere verbatim,
/// and the cross-segment fold is unchanged.
#[test]
fn compaction_preserves_the_effective_record_set() {
    let vault = temp_vault("fold-preserved");
    // A: two snapshots (the first superseded) + a delta after the last.
    let first = create_and_close(&vault, "Chain A", "closed");
    let a_snapshot = archive::archive_line(&first).unwrap();
    let a_delta_before = delta_fn(
        &archive::DeltaAction::CommentAdd {
            body: "before the re-snapshot".to_string(),
            author: "a".to_string(),
            reply_to: None,
        },
        &first.id,
        "2026-08-05T01:00:00Z",
    );
    let mut resnapped = first.clone();
    resnapped.labels.push("post".to_string());
    let a_snapshot_2 = archive::archive_line(&resnapped).unwrap();
    let a_delta_after = delta_fn(
        &archive::DeltaAction::HistoryAppend {
            text: "note: after".to_string(),
        },
        &first.id,
        "2026-08-05T02:00:00Z",
    );
    // B: an orphan chain — deltas whose snapshot lives in the segment.
    let spanning = create_and_close(&vault, "Spans two files", "closed");
    let b_snapshot = archive::archive_line(&spanning).unwrap();
    let b_current_delta = delta_fn(
        &archive::DeltaAction::CommentAdd {
            body: "delta in the current file".to_string(),
            author: "b".to_string(),
            reply_to: None,
        },
        &spanning.id,
        "2026-08-05T03:00:00Z",
    );
    // C: an orphan delta with no snapshot anywhere (doctor-flagged, kept).
    let orphan_only = delta_fn(
        &archive::DeltaAction::HistoryAppend {
            text: "orphan".to_string(),
        },
        "NASK-orphan01",
        "2026-08-05T04:00:00Z",
    );

    // The segment carries B's snapshot; the current file carries
    // everything else.
    let segment = vault
        .issues_dir()
        .join(".archive")
        .join("closed-2026-07-001.jsonl");
    fs::write(&segment, format!("{b_snapshot}\n")).unwrap();
    write_archive_lines(
        &vault,
        "closed.jsonl",
        &[
            a_snapshot,
            a_delta_before,
            a_snapshot_2,
            a_delta_after,
            b_current_delta,
            orphan_only,
        ],
    );

    let before = effective_record_set(&vault);
    assert_eq!(
        before.len(),
        2,
        "two effective records (A and B); an orphan chain folds to none: {before:?}"
    );
    assert!(before.contains_key(&first.id), "{before:?}");
    assert!(before.contains_key(&spanning.id), "{before:?}");

    // Compaction never removes an effective record: the chop drops A's
    // superseded first snapshot and its pre-snapshot delta only.
    let reports = compact_global_log(&vault);
    assert!(
        reports
            .iter()
            .any(|report| report.before_lines > report.after_lines),
        "{reports:?}"
    );
    assert_eq!(
        effective_record_set(&vault),
        before,
        "compaction must leave every id folding to the same record"
    );
    // The orphan chain has no effective record to fold to, so it is kept
    // verbatim rather than laundered away.
    let compacted = archive_text(&vault, "closed.jsonl");
    assert!(
        compacted.contains("NASK-orphan01") && compacted.contains("orphan"),
        "an orphan chain is never dropped: {compacted}"
    );

    // Idempotent: a second pass over an already-canonical log changes no
    // record and no line, and rewrites no file.
    let second = compact_global_log(&vault);
    assert!(
        second.is_empty(),
        "a second pass changes no file: {second:?}"
    );
    assert_eq!(
        effective_record_set(&vault),
        before,
        "a no-op compaction must not disturb the fold"
    );

    // And the segment's own lines all fold, so the set-level chop leaves it
    // byte-identical.
    assert_eq!(
        fs::read_to_string(&segment).unwrap(),
        format!("{b_snapshot}\n"),
        "a segment whose lines all fold is not rewritten"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn custom_archive_statuses_archive_other_statuses() {
    let vault = temp_vault("custom-statuses");
    set_archive_config(&vault, "archive:\n  archive_statuses: [deferred]\n");

    let mut issue = nask_core::issue::create_issue(&vault, "Park me", None).unwrap();
    issue
        .set_status(IssueStatus::Deferred, "2026-08-04T10:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    assert!(
        !vault
            .issues_dir()
            .join("deferred")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists(),
        "configured archive statuses compact on write"
    );
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Deferred);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_statuses_add_review_compacts_review_too() {
    let vault = temp_vault("review-compacts");
    set_archive_config(&vault, "archive:\n  archive_statuses: [closed, review]\n");

    // A closed issue compacts...
    let mut closed = nask_core::issue::create_issue(&vault, "Closed one", None).unwrap();
    closed.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &closed).unwrap();
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", closed.id, closed.slug))
            .exists(),
        "closed still compacts"
    );

    // ...and so does an issue moved to review.
    let mut in_review = nask_core::issue::create_issue(&vault, "Under review", None).unwrap();
    in_review
        .set_status(IssueStatus::Review, "2026-08-04T11:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &in_review).unwrap();
    assert!(
        !vault
            .issues_dir()
            .join("review")
            .join(format!("{}-{}.md", in_review.id, in_review.slug))
            .exists(),
        "a status added to archive_statuses compacts on write"
    );
    let read_back = nask_core::issue::read_issue(&vault, &in_review.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Review);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn status_removed_from_archive_list_stays_markdown() {
    let vault = temp_vault("no-compact");
    set_archive_config(&vault, "archive:\n  archive_statuses: []\n");

    let mut issue = nask_core::issue::create_issue(&vault, "Keep me", None).unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let path = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(
        path.is_file(),
        "a status removed from archive_statuses stays markdown"
    );
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Closed);
    assert_eq!(read_back.title, "Keep me");
    fs::remove_dir_all(&vault.root).ok();
}

// ── minimal init ─────────────────────────────────────────────────────

#[test]
fn init_writes_minimal_config_no_archive_block() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-archive-minimal-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();

    let yaml = fs::read_to_string(dir.join(".nask").join("nask.yaml")).unwrap();
    // Minimal init writes only version and prefix.
    assert!(yaml.contains("version: \"1\""), "missing version in {yaml}");
    assert!(yaml.contains("prefix: NASK"), "missing prefix in {yaml}");
    // No archive block — defaults are compiled into the binary.
    assert!(
        !yaml.contains("archive:"),
        "archive block must not be in minimal init: {yaml}"
    );
    // No schema.yaml — schema stays built-in-only.
    assert!(
        !dir.join(".nask").join("schema.yaml").exists(),
        "schema.yaml must not be written"
    );

    // The compiled-in defaults apply — DERIVED from the simple machine the
    // keyless vault runs: closing compacts, and every reachable status
    // hydrates.
    let config = ArchiveConfig::load_from_config(&yaml).unwrap();
    assert_eq!(
        config.hydrate_statuses,
        vec![
            IssueStatus::Open,
            IssueStatus::InProgress,
            IssueStatus::Blocked,
            IssueStatus::Deferred,
            IssueStatus::Closed,
        ]
    );
    let issue = create_and_close(&vault, "Minimal close", "done");
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists(),
        "built-in default: closed compacts even without archive: block"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_write_full_writes_archive_block() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-archive-full-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init_full(&dir, "NASK").unwrap();
    let _ = vault;

    let yaml = fs::read_to_string(dir.join(".nask").join("nask.yaml")).unwrap();
    for fragment in [
        "archive:",
        "archive_statuses: [closed]",
        "hydrate_statuses:",
    ] {
        assert!(
            yaml.contains(fragment),
            "missing {fragment:?} in --write-full: {yaml}"
        );
    }
    // The rotation bound is pinned LITERALLY, independent of the function
    // that renders it: dropping the block from the generator must fail
    // here, not silently keep both the golden and the generator green.
    assert!(
        yaml.contains("  segment:\n    max_bytes: 5242880\n"),
        "--write-full must write the archive segment bound: {yaml}"
    );
    // ... and the written config resolves to the default bound.
    let written = ArchiveConfig::load_from_config(&yaml).unwrap();
    assert_eq!(written.segment_max_bytes, SEAL_BOUND);
    // Still no schema.yaml even with --write-full.
    assert!(
        !dir.join(".nask").join("schema.yaml").exists(),
        "schema.yaml must not be written even with --write-full"
    );

    // The written block is the DERIVED reality for the simple workflow:
    // the FSM chain never lands in a fresh simple vault.
    assert!(
        yaml.contains("hydrate_statuses: [open, in_progress, blocked, deferred, closed]\n"),
        "--write-full must write the derived simple hydrate set: {yaml}"
    );
    assert!(
        !yaml.contains("needs_changes"),
        "the full-FSM chain must not surface: {yaml}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_write_full_fsm_writes_the_static_equivalent_block() {
    // The explicit-FSM full write is byte-identical to the static block
    // (the derivation reproduces the static lists exactly).
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-archive-full-fsm-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault =
        Vault::init_with_workflow(&dir, "NASK", nask_core::workflow::InitWorkflow::Fsm, true)
            .unwrap();
    let _ = vault;
    let yaml = fs::read_to_string(dir.join(".nask").join("nask.yaml")).unwrap();
    assert!(
        yaml.contains(
            "hydrate_statuses: [open, in_progress, review, needs_changes, fix, re_review, integrate, blocked, deferred, closed]\n"
        ),
        "{yaml}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The written config surface carries no eviction or retention key: a fresh
/// `init --write-full` vault would otherwise refuse its own config.
#[test]
fn archive_config_surface_has_no_eviction_keys() {
    for (index, workflow) in [
        nask_core::workflow::InitWorkflow::Simple,
        nask_core::workflow::InitWorkflow::Fsm,
    ]
    .into_iter()
    .enumerate()
    {
        let dir = nask_core::test_support::scratch_path(format!(
            "nask-archive-surface-{}-{index}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Vault::init_with_workflow(&dir, "NASK", workflow, true).unwrap();

        let yaml = fs::read_to_string(dir.join(".nask").join("nask.yaml")).unwrap();
        for retired in ["hard_limit", "protected_statuses", "retention"] {
            assert!(
                !yaml.contains(retired),
                "the written surface must not carry the retired key {retired:?}: {yaml}"
            );
        }
        // The written block still loads — a fresh full vault is valid.
        let config = ArchiveConfig::load_from_config(&yaml)
            .unwrap_or_else(|error| panic!("the written config must load: {error}"));
        assert_eq!(config.archive_statuses, vec![IssueStatus::Closed]);
        // The built-in default fragment carries no retired key either.
        let built_in =
            nask_core::workflow::default_config_fragment(&nask_core::workflow::default_simple());
        assert!(
            ArchiveConfig::load_from_config(&built_in).is_ok(),
            "the compiled-in default fragment must load: {built_in}"
        );
        fs::remove_dir_all(&dir).ok();
    }
}

// ---------------------------------------------------------------------------
// resolution: unknown ids still fail with NotFound
// ---------------------------------------------------------------------------
#[test]
fn read_issue_unknown_id_stays_not_found() {
    let vault = temp_vault("not-found");
    create_and_close(&vault, "Present", "done");
    assert!(matches!(
        nask_core::issue::read_issue(&vault, "NASK-zzzzzz"),
        Err(IssueError::NotFound(_))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// scoped archive ignore file: trash.jsonl ignored in the issues tree's
// `.gitignore`, closed.jsonl stays tracked, and the repository root is
// never touched.
// ---------------------------------------------------------------------------

#[test]
fn init_writes_scoped_archive_gitignore_ignoring_trash_keeping_closed() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-gitignore-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("issues")).unwrap();
    Vault::init(&dir, "NASK").unwrap();

    // The archive rules live in `issues/.gitignore`; init never writes
    // the repository-root `.gitignore`.
    assert!(
        !dir.join(".gitignore").exists(),
        "init must never write the repository-root .gitignore"
    );
    let gitignore = fs::read_to_string(dir.join("issues/.gitignore")).unwrap();
    assert!(
        gitignore.contains(nask_core::hygiene::TRASH_ARCHIVE_PATTERN),
        "trash.jsonl must be ignored: {gitignore}"
    );
    // No *pattern* may target closed.jsonl (comments may mention it).
    assert!(
        gitignore
            .lines()
            .all(|line| !line.trim_start().starts_with("closed.jsonl")),
        "closed.jsonl must stay trackable: {gitignore}"
    );

    // Idempotent: re-init does not duplicate the section.
    Vault::init(&dir, "NASK").unwrap();
    let again = fs::read_to_string(dir.join("issues/.gitignore")).unwrap();
    assert_eq!(
        again, gitignore,
        "re-init must not duplicate the scoped gitignore section"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn git_check_ignore_trash_ignored_closed_tracked() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitignore-check-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("issues/.archive")).unwrap();
    fs::create_dir_all(dir.join("issues/proj/.archive")).unwrap();
    Vault::init(&dir, "NASK").unwrap();

    // A real git repository: the archive files exist as nask would write
    // them; `git check-ignore` must say trash is ignored and closed is not.
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap()
    };
    if !git(&["--version"]).status.success() {
        eprintln!("git unavailable — skipping check-ignore semantics");
        fs::remove_dir_all(&dir).ok();
        return;
    }
    assert!(git(&["init", "-q"]).status.success());
    let archive_dir = dir.join("issues/.archive");
    fs::write(archive_dir.join("trash.jsonl"), "{}\n").unwrap();
    fs::write(archive_dir.join("closed.jsonl"), "{}\n").unwrap();
    fs::write(dir.join("issues/proj/.archive/trash.jsonl"), "{}\n").unwrap();
    fs::write(dir.join("issues/proj/.archive/closed.jsonl"), "{}\n").unwrap();

    // The scoped `**/.archive/trash.jsonl` covers the global and every
    // per-project delete log; `closed.jsonl` stays trackable in both.
    for (path, ignored) in [
        ("issues/.archive/trash.jsonl", true),
        ("issues/.archive/closed.jsonl", false),
        ("issues/proj/.archive/trash.jsonl", true),
        ("issues/proj/.archive/closed.jsonl", false),
    ] {
        let output = git(&["check-ignore", "-q", "--", path]);
        let verdict = output.status.success();
        assert_eq!(
            verdict,
            ignored,
            "check-ignore verdict for {path}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    // And git add accepts closed.jsonl while refusing trash.jsonl.
    let add_closed = git(&["add", "-n", "issues/.archive/closed.jsonl"]);
    assert!(
        add_closed.status.success()
            && String::from_utf8_lossy(&add_closed.stdout).contains("closed.jsonl"),
        "closed.jsonl must be addable"
    );
    let add_trash = git(&["add", "-n", "issues/.archive/trash.jsonl"]);
    let trash_out = String::from_utf8_lossy(&add_trash.stdout);
    assert!(
        !trash_out.contains("trash.jsonl"),
        "trash.jsonl must be invisible to git add: {trash_out}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// markdown_files walk: .archive/ holds JSONL, not markdown, and must be
// skipped by every markdown walk
// ---------------------------------------------------------------------------

#[test]
fn markdown_files_skips_archive_directory() {
    let vault = temp_vault("walk-skips-archive");
    let issue = nask_core::issue::create_issue(&vault, "Walked", None).unwrap();
    fs::create_dir_all(vault.issues_dir().join(".archive")).unwrap();
    fs::write(
        vault.issues_dir().join(".archive").join("stray.md"),
        "not a real archive markdown\n",
    )
    .unwrap();

    let files = nask_core::index::markdown_files(&vault, &vault.issues_dir()).unwrap();
    assert!(
        files
            .iter()
            .all(|p| !p.to_string_lossy().contains(".archive")),
        ".archive must be skipped by markdown_files: {files:?}"
    );
    assert!(
        files.iter().any(|p| p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&issue.id))),
        "the real issue file must still be listed (id prefix: {})",
        issue.id
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Archive v2: structured history/subtasks fields, direct JSON mutation,
// and serde-default missing-field handling.
// ---------------------------------------------------------------------------

/// The archived record's raw JSON line parses to an Issue whose
/// `history` carries structured `{at, action}` objects and whose
/// `subtasks` carries the checklist state — and both round-trip.
#[test]
fn archive_v2_records_carry_structured_history_and_subtasks() {
    let vault = temp_vault("v2-structured");
    let mut issue = nask_core::issue::create_issue(
        &vault,
        "Structured",
        Some("## Subtasks\n\n- [ ] one\n- [x] two\n"),
    )
    .unwrap();
    issue
        .set_status(IssueStatus::InProgress, "2026-08-04T10:00:00Z")
        .unwrap();
    issue
        .close("done for real", "2026-08-04T11:00:00Z", true)
        .expect("close");
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let line = archive_text(&vault, "closed.jsonl");
    // Structured history: objects with at/action, not flat strings.
    assert!(
        line.contains(
            r#""history":[{"at":"2026-08-04T10:00:00Z","action":"status: open -> in_progress""#
        ),
        "{line}"
    );
    // Structured subtasks: the checklist state parsed out of the body.
    assert!(
        line.contains(r#""subtasks":[{"text":"one","done":false},{"text":"two","done":true}]"#),
        "{line}"
    );

    // Round-trip: the parsed record keeps the same flat history strings
    // in memory (markdown form) and the structured subtask state.
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(
        read_back.history,
        vec![
            "2026-08-04T10:00:00Z status: open -> in_progress".to_string(),
            "2026-08-04T11:00:00Z closed: done for real".to_string(),
        ],
        "{:?}",
        read_back.history
    );
    assert_eq!(
        read_back.subtasks,
        vec![
            nask_core::issue::SubtaskEntry {
                text: "one".to_string(),
                done: false,
            },
            nask_core::issue::SubtaskEntry {
                text: "two".to_string(),
                done: true,
            },
        ]
    );
    // Re-archiving the read-back record is byte-stable in effect: the
    // canonical-line hash marker is deterministic (no drift) and the
    // canonical line carries no marker of its own.
    let line = archive_text(&vault, "closed.jsonl");
    let json: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        json["content_hash"].as_str().unwrap(),
        nask_core::archive::content_hash(&archive::canonical_snapshot_line(&read_back)),
        "stored record must carry its own canonical hash"
    );
    assert!(
        !archive::canonical_line(&read_back).contains("content_hash"),
        "the canonical line is the record without its marker"
    );
    // Every line still parses (doctor's archive check).
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

/// An archive line with the v2 structured history but without the
/// optional fields (`subtasks`, `comments`) still parses — serde
/// defaults fill them in as empty (missing-field defaulting, not
/// migration code).
#[test]
fn archive_line_without_optional_fields_parses_via_serde_defaults() {
    let vault = temp_vault("defaults");
    fs::create_dir_all(vault.issues_dir().join(".archive")).unwrap();
    let line = r#"{"id":"NASK-def","title":"Defaults","type":"task","parent":null,"status":"closed","priority":"PriorityUnassigned","labels":[],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T01:00:00Z","content_hash":"sha256:old","body":"body","history":[{"at":"2026-08-01T01:00:00Z","action":"status: open -> closed"}]}"#;
    fs::write(
        vault.issues_dir().join(".archive").join("closed.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();

    let record = nask_core::issue::read_issue(&vault, "NASK-def").unwrap();
    assert_eq!(record.title, "Defaults");
    assert_eq!(
        record.history,
        vec!["2026-08-01T01:00:00Z status: open -> closed".to_string()]
    );
    assert!(record.subtasks.is_empty(), "no subtasks field -> empty");
    assert!(record.comments.is_empty(), "no comments field -> empty");
    // Re-serialization keeps the structured v2 form.
    let line2 = archive::archive_line(&record).unwrap();
    assert!(
        line2.contains(
            r#""history":[{"at":"2026-08-01T01:00:00Z","action":"status: open -> closed"}]"#
        ),
        "{line2}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_mutations_refuse_a_trashed_issue() {
    // The direct-JSON archive mutation family (comment / subtask / history)
    // refuses a trash record — deletion is terminal; restore is the
    // reversal.
    let vault = temp_vault("trash-direct-mutation");
    let issue = nask_core::issue::create_issue(&vault, "Trash mutation", Some("body")).unwrap();
    let token = issue.version();
    nask_core::issue::delete_issue_checked(&vault, &issue.id, &token).unwrap();

    let error = archive::archive_comment_add(
        &vault,
        &issue.id,
        "comment on trash",
        "alice",
        "2026-09-13T00:00:00Z",
        None,
    )
    .expect_err("archive_comment_add must refuse a trashed issue");
    assert!(
        error.to_string().contains("trashed"),
        "the refusal is loud: {error}"
    );
    let error = archive::archive_subtask_set(
        &vault,
        &issue.id,
        1,
        true,
        None,
        "2026-09-13T00:00:00Z",
        None,
    )
    .expect_err("archive_subtask_set must refuse a trashed issue");
    assert!(
        error.to_string().contains("trashed"),
        "the refusal is loud: {error}"
    );
    let error =
        archive::archive_history_append(&vault, &issue.id, "comment added", "2026-09-13T00:00:00Z")
            .expect_err("archive_history_append must refuse a trashed issue");
    assert!(
        error.to_string().contains("trashed"),
        "the refusal is loud: {error}"
    );

    // The deleted record is untouched and no live file appeared.
    let trashed = archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record");
    assert!(
        trashed.comments.is_empty(),
        "the deleted record is untouched: {:?}",
        trashed.comments
    );
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue.id).is_err(),
        "no live file may be resurrected"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Direct JSON mutation: comment add on an archived issue edits the
/// record's JSON in place (no markdown file appears, no round-trip).
#[test]
fn archived_comment_add_mutates_json_directly() {
    let vault = temp_vault("direct-comment");
    let issue = create_and_close(&vault, "Commented", "closed");
    let before = archive_text(&vault, "closed.jsonl");
    assert!(!before.contains("comments"), "{before}");

    let comment = archive::archive_comment_add(
        &vault,
        &issue.id,
        "Direct comment",
        "alice",
        "2026-08-05T00:00:00Z",
        None,
    )
    .expect("direct comment add");
    assert_eq!(comment.id, "c1");

    // No markdown file materialized.
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists(),
        "direct mutation must not materialize markdown"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "corrected record appended");
    // The corrected record is a delta line, not a full snapshot.
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"comment_add""#),
        "comment mutation must append a delta record: {line}"
    );
    // The delta carries a canonical-line hash marker.
    assert!(
        line.contains(r#""content_hash":"sha256:"#),
        "delta must carry the canonical-line hash: {line}"
    );
    // The effective record reads back with the comment threaded and the
    // history entry + updated_at the pre-delta mutation produced.
    let read_back = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert_eq!(read_back.comments.len(), 1);
    assert_eq!(read_back.comments[0].body, "Direct comment");
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h.ends_with("comment added: c1")),
        "history entry from delta fold: {:?}",
        read_back.history
    );
    assert!(
        read_back.updated_at.ends_with("2026-08-05T00:00:00Z")
            || read_back.updated_at.contains("2026-08-05T00:00:00Z")
    );
    // Hash is self-consistent.
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Direct JSON mutation: subtask set on an archived issue flips the
/// marker inside the record's body and refreshes the structured state.
#[test]
fn archived_subtask_set_mutates_json_directly() {
    let vault = temp_vault("direct-subtask");
    let mut issue = nask_core::issue::create_issue(
        &vault,
        "Subtasks",
        Some("## Subtasks\n\n- [ ] one\n- [ ] two\n"),
    )
    .unwrap();
    issue
        .close("closed with subtasks", "2026-08-04T10:00:00Z", true)
        .expect("close with force");
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let change = archive::archive_subtask_set(
        &vault,
        &issue.id,
        2,
        true,
        Some("verified"),
        "2026-08-05T01:00:00Z",
        Some("bob"),
    )
    .expect("direct subtask set");
    assert!(change.changed);
    assert_eq!(change.item.text, "two");

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "corrected record appended");
    // The corrected record is a delta line, not a full snapshot.
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"subtask_set""#),
        "subtask mutation must append a delta record: {line}"
    );
    // The effective record folds the delta: body marker flipped,
    // structured state refreshed, history entry recorded.
    let read_back = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert!(
        read_back.body.contains(
            r"## Subtasks

- [ ] one
- [x] two"
        ),
        "body marker folded: {:?}",
        read_back.body
    );
    assert_eq!(
        read_back.subtasks,
        vec![
            nask_core::issue::SubtaskEntry {
                text: "one".to_string(),
                done: false,
            },
            nask_core::issue::SubtaskEntry {
                text: "two".to_string(),
                done: true,
            },
        ]
    );
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h.ends_with("subtask 2 done by bob — verified")),
        "history entry from delta fold: {:?}",
        read_back.history
    );
    // No markdown file appeared.
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists()
    );
    // A no-op set changes nothing.
    let noop = archive::archive_subtask_set(
        &vault,
        &issue.id,
        2,
        true,
        Some("again"),
        "2026-08-05T02:00:00Z",
        None,
    )
    .expect("no-op set");
    assert!(!noop.changed, "already done");
    assert_eq!(
        archive_text(&vault, "closed.jsonl").lines().count(),
        2,
        "no new line"
    );
    // Out-of-range index errors loudly.
    let err = archive::archive_subtask_set(
        &vault,
        &issue.id,
        9,
        true,
        None,
        "2026-08-05T03:00:00Z",
        None,
    )
    .expect_err("index 9 does not exist");
    assert!(err.to_string().contains("out of range"), "{err}");
    // Hash is self-consistent.
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Direct JSON mutation: a line-break subtask reason is refused before the
/// archived record is touched. The shared single-line guard runs before
/// any mutation, so no delta line is appended and the record stays
/// readable.
#[test]
fn archived_subtask_set_rejects_line_break_reasons_without_appending() {
    let vault = temp_vault("direct-subtask-linebreak");
    let issue = create_and_close(&vault, "Line-break subtask", "closed");
    let before = archive_text(&vault, "closed.jsonl");
    let err = archive::archive_subtask_set(
        &vault,
        &issue.id,
        1,
        true,
        Some("first line\nsecond line"),
        "2026-08-05T01:00:00Z",
        Some("bob"),
    )
    .expect_err("a line-break reason must be refused");
    assert!(
        matches!(
            err,
            archive::ArchiveError::Subtask(nask_core::subtask::SubtaskError::LineBreak(_))
        ),
        "the shared line-safety guard reports a line break: {err:?}"
    );
    assert!(
        err.to_string().contains("single line"),
        "the refusal names the single-line contract: {err}"
    );
    let after = archive_text(&vault, "closed.jsonl");
    assert_eq!(before, after, "no delta line is appended on refusal");
    fs::remove_dir_all(&vault.root).ok();
}

/// Direct JSON mutation: history append on an archived record.
#[test]
fn archived_history_append_mutates_json_directly() {
    let vault = temp_vault("direct-history");
    let issue = create_and_close(&vault, "Historic", "closed");
    let before = archive_text(&vault, "closed.jsonl");
    let before_history_count = before.matches(r#""history":"#).count();

    archive::archive_history_append(&vault, &issue.id, "note: audited", "2026-08-06T00:00:00Z")
        .expect("history append");

    let text = archive_text(&vault, "closed.jsonl");
    // The corrected record is a delta line — fold carries the entry.
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"history_append""#),
        "history mutation must append a delta record: {line}"
    );
    assert!(
        before_history_count > 0,
        "the original record had history: {before}"
    );
    let read_back = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert!(
        read_back
            .history
            .iter()
            .any(|h| h.contains("note: audited")),
        "{:?}",
        read_back.history
    );
    // Mutating a non-archived id errors loudly.
    let err =
        archive::archive_history_append(&vault, "NASK-nope", "x", "t").expect_err("not archived");
    assert!(
        err.to_string().contains("not found in the archive"),
        "{err}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Atomic archive writes: the append/re-append path is
// validated-temp-plus-rename, so a failed write leaves no partial record
// and in-place record mutation never drops a line.
// ---------------------------------------------------------------------------

/// Count leftover archive temp files under one archive directory.
fn archive_temp_count(archive_dir: &std::path::Path) -> usize {
    fs::read_dir(archive_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("nask-archive-")
        })
        .count()
}

#[test]
fn archived_comment_add_is_atomic_with_no_partial_record_on_failure() {
    let vault = temp_vault("atomic-comment");
    let issue = create_and_close(&vault, "Atomic comment", "closed");
    let archive_dir = vault.issues_dir().join(".archive");
    let before = archive_text(&vault, "closed.jsonl");
    assert_eq!(before.lines().count(), 1);

    // Make the archive directory read-only so the temp-file+rename step
    // fails at the temp creation stage. The append must fail loudly, the
    // record must not be truncated, and no temp files may remain.
    let mut permissions = fs::metadata(&archive_dir).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&archive_dir, permissions.clone()).unwrap();

    let result = archive::archive_comment_add(
        &vault,
        &issue.id,
        "must fail",
        "alice",
        "2026-08-07T00:00:00Z",
        None,
    );
    let restored = {
        use std::os::unix::fs::PermissionsExt;
        fs::Permissions::from_mode(permissions.mode() | 0o200)
    };
    fs::set_permissions(&archive_dir, restored).unwrap();

    assert!(result.is_err(), "a failed archive write must error");
    assert_eq!(
        archive_text(&vault, "closed.jsonl"),
        before,
        "a failed atomic write must leave the archive byte-identical"
    );
    assert_eq!(
        archive_temp_count(&archive_dir),
        0,
        "no partial temp files may survive a failed archive write"
    );
    let read_back = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert!(
        read_back.comments.is_empty(),
        "no mutation may be visible after a failed write"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_write_with_no_records_never_drops_a_record() {
    // Contract: "Archive JSONL writes ... never silently drop records."
    // A write_archived on an id whose log has multiple records for OTHER
    // ids must preserve every one of them byte-for-byte apart from the
    // appended corrected record.
    let vault = temp_vault("no-drop");
    let a = create_and_close(&vault, "Alpha", "closed");
    let b = create_and_close(&vault, "Beta", "closed");
    let before = archive_text(&vault, "closed.jsonl");
    assert_eq!(before.lines().count(), 2);

    // Mutate the first record in place (comment add) — the corrected
    // record appends; the second record must survive untouched.
    let mut record = archive::read_archived(&vault, &a.id).unwrap().unwrap();
    record
        .add_comment("in-place", "alice", "2026-08-07T01:00:00Z", None)
        .unwrap();
    archive::write_archived(&vault, &record).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 3, "one corrected record appended");
    // Every original line is still present.
    for line in before.lines() {
        assert!(text.contains(line), "original record must survive: {line}");
    }
    // The corrected record carries the new comment and a fresh hash.
    let new_line = text.lines().last().unwrap();
    assert!(new_line.contains("in-place"));
    // Reads resolve the corrected record; the second issue is untouched.
    assert_eq!(
        archive::read_archived(&vault, &a.id)
            .unwrap()
            .unwrap()
            .comments[0]
            .body,
        "in-place"
    );
    assert_eq!(
        archive::read_archived(&vault, &b.id)
            .unwrap()
            .unwrap()
            .title,
        "Beta"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_archived_rejects_corrupt_line_without_touching_healthy_records() {
    // Contract: JSONL corruption is rejected, never silently dropped. A
    // corrupt line in the log must surface as a loud error anywhere the
    // write path touches it, and the healthy records must keep resolving.
    let vault = temp_vault("corrupt-reject");
    let issue = create_and_close(&vault, "Healthy", "closed");
    let archive_dir = vault.issues_dir().join(".archive");
    let archive_path = archive_dir.join("closed.jsonl");

    // Append a corrupt line (hand-written garbage).
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&archive_path)
        .unwrap();
    file.write_all(b"{not json\n").unwrap();
    drop(file);

    // A read of the healthy record still resolves (reads stay lenient).
    let read_back = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert_eq!(read_back.title, "Healthy");

    // A write that must rewrite the archive log (the corrupted record is
    // the effective last record for the id after the mutation) rejects
    // loudly instead of silently dropping the corrupt line.
    let mut record = read_back;
    record
        .add_comment("post-corruption", "alice", "2026-08-07T02:00:00Z", None)
        .unwrap();
    let err = archive::write_archived(&vault, &record).expect_err("corrupt log line");
    let rendered = err.to_string();
    assert!(rendered.contains("invalid archive record"), "{rendered}");
    assert!(
        rendered.contains("issues/.archive/closed.jsonl"),
        "the log path is vault-relative: {rendered}"
    );
    assert!(
        !rendered.contains(&vault.root.display().to_string()),
        "the log path names no absolute root: {rendered}"
    );
    // The corrupt line is still physically present (no silent repair).
    let text = archive_text(&vault, "closed.jsonl");
    assert!(text.contains("{not json"), "no silent record loss");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_in_place_mutation_uses_temp_plus_rename() {
    // The in-place record mutation (comment/subtask/metadata) writes
    // through the same atomic temp+rename seam as every other archive
    // write — the atomic-write contract for the JSONL path. Verify a
    // successful in-place mutation leaves no temp files behind.
    let vault = temp_vault("temp-rename");
    let issue = create_and_close(&vault, "Rename me", "closed");
    let archive_dir = vault.issues_dir().join(".archive");
    archive::archive_comment_add(
        &vault,
        &issue.id,
        "in-place",
        "alice",
        "2026-08-07T03:00:00Z",
        None,
    )
    .unwrap();
    assert_eq!(
        archive_temp_count(&archive_dir),
        0,
        "no temp files may remain after a successful archive write"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2);
    assert!(text.lines().last().unwrap().contains("in-place"));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// concurrent archive appenders must not drop records. The
// validated-temp-plus-rename writer is safe single-writer, but two processes
// (CLI + MCP server) that both read-modify-rename the same log without a
// shared lock lose the second writer's record, so every archive write is
// serialized under a per-archive-path flock shared across processes. The
// regression below proves the serialization: both records survive.
// ---------------------------------------------------------------------------

/// Spawn a writer thread that creates a fresh issue and appends its
/// canonical archive record to `closed.jsonl`, with independent cloned
/// vault state — each writer performs its own read-validate-rewrite
/// cycle exactly like a separate process. Returns the writer's join
/// handle; the barrier synchronizes the two starts.
fn spawn_archive_writer(
    vault_root: &std::path::Path,
    barrier: Arc<Barrier>,
    title: &'static str,
) -> JoinHandle<String> {
    let root = vault_root.to_path_buf();
    std::thread::spawn(move || {
        let vault = Vault::discover(&root).expect("discover vault");
        let issue =
            nask_core::issue::create_issue(&vault, title, Some("body text")).expect("create issue");
        let arc_line = nask_core::archive::archive_line(&issue).expect("archive line");
        barrier.wait();
        nask_core::edit_batch::append_archive_line(
            &vault,
            &std::path::PathBuf::from("closed.jsonl"),
            &arc_line,
        )
        .expect("append must succeed");
        issue.id
    })
}

#[test]
fn concurrent_archive_appenders_keep_both_records() {
    // A two-writer race on one closed.jsonl must keep BOTH records: the
    // serialized writer guarantees no read-modify-rename interleaves.
    let vault = temp_vault("race-lock");
    let barrier = Arc::new(Barrier::new(3));
    let handle = spawn_archive_writer(&vault.root, barrier.clone(), "Alone one");
    let second = spawn_archive_writer(&vault.root, barrier.clone(), "Alone two");
    barrier.wait();
    let id_a = handle.join().expect("writer one");
    let id_b = second.join().expect("writer two");

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(
        text.lines().count(),
        2,
        "both concurrent appends must survive: {text}"
    );
    assert!(text.contains(&id_a), "first record missing: {text}");
    assert!(text.contains(&id_b), "second record missing: {text}");
    // Both records must resolve through the normal read path.
    assert!(
        archive::read_archived(&vault, &id_a).unwrap().is_some(),
        "record {id_a} must resolve"
    );
    assert!(
        archive::read_archived(&vault, &id_b).unwrap().is_some(),
        "record {id_b} must resolve"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_archive_mutation_vs_append_keeps_both_records() {
    // An in-place JSON mutation (the MCP observer pattern writes a
    // corrected record through the archive seam) racing a parallel raw
    // append (a CLI close) on the same log. The serialized writer must
    // keep the caller's record AND the in-place corrected record.
    let vault = temp_vault("race-mutate");
    let issue = create_and_close(&vault, "Race mutate", "closed");
    let barrier = Arc::new(Barrier::new(3));
    let join_raw = spawn_archive_writer(&vault.root, barrier.clone(), "Raw closer");
    let join_mut = {
        let root = vault.root.clone();
        let id = issue.id.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            barrier.wait();
            let mut record = archive::read_archived(&vault, &id)
                .unwrap()
                .expect("record exists");
            record
                .add_comment("race-comment", "alice", "2026-08-07T04:00:00Z", None)
                .unwrap();
            nask_core::edit_batch::append_archive_line(
                &vault,
                &nask_core::archive::archive_path_for_log(&vault, "closed.jsonl"),
                &nask_core::archive::archive_line(&record).expect("archive line"),
            )
            .expect("in-place append must succeed");
        })
    };
    barrier.wait();
    let raw_id = join_raw.join().expect("raw writer");
    join_mut.join().expect("mutation writer");

    let text = archive_text(&vault, "closed.jsonl");
    assert!(text.contains(&raw_id), "raw append lost: {text}");
    assert!(
        text.contains("race-comment"),
        "in-place corrected record lost: {text}"
    );
    let resolved = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("resolvable");
    assert_eq!(resolved.comments[0].body, "race-comment");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn corrupt_archive_line_rejected_loudly_under_lock() {
    // Locking must not weaken the corruption contract: a corrupt
    // pre-existing line is still rejected loudly through the same
    // validated rewrite, never laundered.
    let vault = temp_vault("corrupt-lock");
    let issue = create_and_close(&vault, "Healthy under lock", "closed");
    let archive_path = archive_path(&vault, "closed.jsonl");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&archive_path)
        .unwrap();
    file.write_all(b"{not json\n").unwrap();
    drop(file);

    let line = nask_core::archive::archive_line(&issue).expect("archive line");
    let err = nask_core::edit_batch::append_archive_line(&vault, &archive_path, &line)
        .expect_err("corrupt line must be rejected under the lock");
    let rendered = err.to_string();
    assert!(rendered.contains("invalid archive record"), "{rendered}");
    assert!(
        rendered.contains("issues/.archive/closed.jsonl"),
        "the log path is vault-relative: {rendered}"
    );
    assert!(
        !rendered.contains(&vault.root.display().to_string()),
        "the log path names no absolute root: {rendered}"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert!(text.contains("{not json"), "no silent record loss");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// archived-record read-modify-write must be ONE per-archive-path critical
// section. If the direct-JSON mutators snapshot the record OUTSIDE the
// flock (read_archived), two processes can derive corrected records from
// different snapshots and overwrite each other (a cross-process lost
// update / TOCTOU). Each of the three mutator pairs below races two
// mutators against the SAME archived record, barrier-synchronized; with
// the locked read (`read_archived_locked` — the flock spans
// read → validate → append) both effects must survive because the later
// reader sees the earlier writer's appended record.
// ---------------------------------------------------------------------------

fn spawn_archive_comment_add(
    root: &std::path::Path,
    id: String,
    body: &'static str,
    barrier: Arc<Barrier>,
) -> JoinHandle<()> {
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        let vault = Vault::discover(&root).expect("discover vault");
        barrier.wait();
        archive::archive_comment_add(&vault, &id, body, "alice", "2026-08-05T01:00:00Z", None)
            .expect("concurrent comment add must succeed");
    })
}

fn spawn_archive_subtask_set(
    root: &std::path::Path,
    id: String,
    barrier: Arc<Barrier>,
) -> JoinHandle<()> {
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        let vault = Vault::discover(&root).expect("discover vault");
        barrier.wait();
        archive::archive_subtask_set(
            &vault,
            &id,
            1,
            true,
            None,
            "2026-08-05T01:00:00Z",
            Some("bob"),
        )
        .expect("concurrent subtask set must succeed");
    })
}

fn spawn_archive_history_append(
    root: &std::path::Path,
    id: String,
    action: &'static str,
    barrier: Arc<Barrier>,
) -> JoinHandle<()> {
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        let vault = Vault::discover(&root).expect("discover vault");
        barrier.wait();
        archive::archive_history_append(&vault, &id, action, "2026-08-05T01:00:00Z")
            .expect("concurrent history append must succeed");
    })
}

#[test]
fn concurrent_comment_and_subtask_mutators_keep_both_effects_on_archived_record() {
    let vault = temp_vault("rmw-comment-subtask");
    let issue = create_and_close(&vault, "Pair one", "closed");
    let barrier = Arc::new(Barrier::new(3));
    let comment_t = spawn_archive_comment_add(
        &vault.root,
        issue.id.clone(),
        "pair-comment",
        barrier.clone(),
    );
    let subtask_t = spawn_archive_subtask_set(&vault.root, issue.id.clone(), barrier.clone());
    barrier.wait();
    comment_t.join().expect("comment thread");
    subtask_t.join().expect("subtask thread");

    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("resolvable");
    assert!(
        effective.comments.iter().any(|c| c.body == "pair-comment"),
        "concurrent comment must survive the raced subtask set: comments={:?}",
        effective.comments
    );
    assert!(
        effective.subtasks.first().is_some_and(|s| s.done),
        "concurrent subtask set must survive the raced comment add: subtasks={:?}",
        effective.subtasks
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_comment_and_history_mutators_keep_both_effects_on_archived_record() {
    let vault = temp_vault("rmw-comment-history");
    let issue = create_and_close(&vault, "Pair two", "closed");
    let barrier = Arc::new(Barrier::new(3));
    let comment_t = spawn_archive_comment_add(
        &vault.root,
        issue.id.clone(),
        "history-pair-comment",
        barrier.clone(),
    );
    let history_t = spawn_archive_history_append(
        &vault.root,
        issue.id.clone(),
        "note: paired",
        barrier.clone(),
    );
    barrier.wait();
    comment_t.join().expect("comment thread");
    history_t.join().expect("history thread");

    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("resolvable");
    assert!(
        effective
            .comments
            .iter()
            .any(|c| c.body == "history-pair-comment"),
        "concurrent comment must survive the raced history append: comments={:?}",
        effective.comments
    );
    assert!(
        effective
            .history
            .iter()
            .any(|h| h.ends_with("note: paired")),
        "concurrent history append must survive the raced comment add: history={:?}",
        effective.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_subtask_and_history_mutators_keep_both_effects_on_archived_record() {
    let vault = temp_vault("rmw-subtask-history");
    let issue = create_and_close(&vault, "Pair three", "closed");
    let barrier = Arc::new(Barrier::new(3));
    let subtask_t = spawn_archive_subtask_set(&vault.root, issue.id.clone(), barrier.clone());
    let history_t = spawn_archive_history_append(
        &vault.root,
        issue.id.clone(),
        "note: paired",
        barrier.clone(),
    );
    barrier.wait();
    subtask_t.join().expect("subtask thread");
    history_t.join().expect("history thread");

    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("resolvable");
    assert!(
        effective.subtasks.first().is_some_and(|s| s.done),
        "concurrent subtask set must survive the raced history append: subtasks={:?}",
        effective.subtasks
    );
    assert!(
        effective
            .history
            .iter()
            .any(|h| h.ends_with("note: paired")),
        "concurrent history append must survive the raced subtask set: history={:?}",
        effective.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// schema-versioned S/D record vocabulary + fold. Snapshot lines carry
// `"kind":"snapshot"` (v2 lines without the key stay valid — zero
// migration); delta lines carry `{"kind":"delta","id","at","action",…}`
// and fold onto the last snapshot for the id in line order. Fold keeps the
// EFFECTIVE-record audit surfaces byte-identical: a log of snapshots reads
// back unchanged, and a snapshot+delta chain folds to the same Issue the
// equivalent sequential direct mutations would. A re-snapshot resets the
// chain; a delta before any snapshot for its id is an orphan — skipped by
// reads, flagged loudly by doctor.
// ---------------------------------------------------------------------------

/// Overwrite an archive log with the given raw lines (test fixtures build
/// both snapshot and delta lines through the archive serializers).
fn write_archive_lines(vault: &Vault, file: &str, lines: &[String]) {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(archive_path(vault, file), text).unwrap();
}

/// A hand-built v2 (kind-less) snapshot line for `issue` — the hash marker
/// over the canonical (hash-without-hash) line exactly as v2 wrote it.
fn v2_legacy_line(issue: &nask_core::issue::Issue) -> String {
    let canonical = archive::canonical_line(issue);
    let hash = archive::content_hash(&canonical);
    let mut text = canonical;
    text.pop(); // trailing '}'
    text.push_str(",\"content_hash\":\"");
    text.push_str(&hash);
    text.push_str("\"}");
    text
}

#[test]
fn snapshot_lines_carry_kind_and_v2_lines_read_unchanged() {
    // New snapshot records carry the kind discriminator; a legacy v2 line
    // (no `kind` key) reads back identically — zero migration.
    let vault = temp_vault("d1-kind");
    let issue = create_and_close(&vault, "Kind check", "closed");
    let text = archive_text(&vault, "closed.jsonl");
    assert!(
        text.contains(r#""kind":"snapshot""#),
        "snapshot line must carry the kind discriminator: {text}"
    );

    // Replace the log with a kind-less v2 line and read it back unchanged.
    let v2 = v2_legacy_line(&issue);
    write_archive_lines(&vault, "closed.jsonl", &[v2]);
    let read_back = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("archived read");
    assert_eq!(read_back.id, issue.id);
    assert_eq!(read_back.title, issue.title);
    assert_eq!(read_back.body, issue.body);
    assert_eq!(read_back.status, issue.status);
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fold_snapshot_plus_deltas_applies_all_effects_in_order() {
    // Snapshot + 3 deltas folds to the state the same mutations applied
    // sequentially would produce.
    let vault = temp_vault("d1-fold");
    let issue = create_and_close(&vault, "Fold chain", "closed");
    let id = issue.id.clone();

    let base = archive::archive_line(&issue).unwrap();
    let d_comment = archive::delta_line(
        &id,
        "2026-08-05T01:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "first note".to_string(),
            author: "alice".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    let d_subtask = archive::delta_line(
        &id,
        "2026-08-05T02:00:00Z",
        &archive::DeltaAction::SubtaskSet {
            index: 1,
            done: true,
            reason: None,
            actor: Some("bob".to_string()),
        },
    )
    .unwrap();
    let d_history = archive::delta_line(
        &id,
        "2026-08-05T03:00:00Z",
        &archive::DeltaAction::HistoryAppend {
            text: "note: folded".to_string(),
        },
    )
    .unwrap();
    write_archive_lines(
        &vault,
        "closed.jsonl",
        &[base, d_comment, d_subtask, d_history],
    );

    let effective = archive::read_archived(&vault, &id)
        .unwrap()
        .expect("folded record");
    assert!(
        effective.comments.iter().any(|c| c.body == "first note"),
        "comment delta must be folded: {effective:?}"
    );
    assert!(
        effective.subtasks.first().is_some_and(|s| s.done),
        "subtask delta must be folded: {:?}",
        effective.subtasks
    );
    assert!(
        effective
            .history
            .iter()
            .any(|h| h.ends_with("note: folded")),
        "history delta must be folded: {:?}",
        effective.history
    );
    assert!(
        effective.updated_at.ends_with("2026-08-05T03:00:00Z"),
        "updated_at must follow the last delta: {}",
        effective.updated_at
    );
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fold_resnapshot_resets_the_chain() {
    // Snapshot + 3 deltas + re-snapshot resolves to the re-snapshot state —
    // a later snapshot supersedes earlier deltas.
    let vault = temp_vault("d1-resnap");
    let issue = create_and_close(&vault, "Fold reset", "closed");
    let id = issue.id.clone();
    let mut reissued = issue.clone();
    reissued
        .add_comment("final state", "carol", "2026-08-05T04:00:00Z", None)
        .unwrap();

    let base = archive::archive_line(&issue).unwrap();
    let d_comment = archive::delta_line(
        &id,
        "2026-08-05T01:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "superseded note".to_string(),
            author: "alice".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    let d_subtask = archive::delta_line(
        &id,
        "2026-08-05T02:00:00Z",
        &archive::DeltaAction::SubtaskSet {
            index: 1,
            done: true,
            reason: None,
            actor: Some("bob".to_string()),
        },
    )
    .unwrap();
    let d_history = archive::delta_line(
        &id,
        "2026-08-05T03:00:00Z",
        &archive::DeltaAction::HistoryAppend {
            text: "note: superseded".to_string(),
        },
    )
    .unwrap();
    let resnap = archive::archive_line(&reissued).unwrap();
    write_archive_lines(
        &vault,
        "closed.jsonl",
        &[base, d_comment, d_subtask, d_history, resnap],
    );

    let effective = archive::read_archived(&vault, &id)
        .unwrap()
        .expect("folded record");
    assert_eq!(effective, reissued, "re-snapshot must win the fold");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn orphan_delta_is_skipped_in_fold_and_flagged_by_doctor() {
    // A delta before any snapshot for its id is an orphan: reads skip it
    // (the fold cannot apply it) and doctor flags it loudly.
    let vault = temp_vault("d1-orphan");
    let issue = create_and_close(&vault, "Orphan base", "closed");
    let id = issue.id.clone();

    let orphan = archive::delta_line(
        &id,
        "2026-08-05T00:30:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "orphaned".to_string(),
            author: "eve".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    let base = archive::archive_line(&issue).unwrap();
    let d_history = archive::delta_line(
        &id,
        "2026-08-05T03:00:00Z",
        &archive::DeltaAction::HistoryAppend {
            text: "note: after snapshot".to_string(),
        },
    )
    .unwrap();
    write_archive_lines(&vault, "closed.jsonl", &[orphan, base, d_history]);

    let effective = archive::read_archived(&vault, &id)
        .unwrap()
        .expect("folded record");
    assert!(
        !effective.comments.iter().any(|c| c.body == "orphaned"),
        "orphan delta must not fold: {:?}",
        effective.comments
    );
    assert!(
        effective
            .history
            .iter()
            .any(|h| h.ends_with("note: after snapshot")),
        "post-snapshot delta must still fold: {:?}",
        effective.history
    );

    let findings = archive::archive_findings(&vault).unwrap();
    let orphaned = findings
        .iter()
        .find(|f| f.line == 1)
        .expect("orphan line 1");
    assert_eq!(
        orphaned.kind,
        archive::ArchiveFindingKind::OrphanDelta,
        "{orphaned:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn bad_kind_value_flags_a_doctor_finding() {
    let vault = temp_vault("d1-badkind");
    let issue = create_and_close(&vault, "BadKind base", "closed");
    let base = archive::archive_line(&issue).unwrap();
    // A line whose `kind` value is neither snapshot nor delta.
    let bad = base.replacen(r#""kind":"snapshot""#, r#""kind":"bogus""#, 1);
    write_archive_lines(&vault, "closed.jsonl", &[base, bad]);
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.kind == archive::ArchiveFindingKind::BadKind),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// delta vocabulary completion: labels, priority, related, supersedes,
// status_event — wire names, fold equivalence and the write paths that
// now emit them.
// ---------------------------------------------------------------------------

#[test]
fn delta_actions_serialize_with_their_snake_case_wire_names() {
    let cases: Vec<(archive::DeltaAction, &str)> = vec![
        (
            archive::DeltaAction::Labels {
                add: vec!["urgent".to_string()],
                remove: Vec::new(),
            },
            "labels",
        ),
        (
            archive::DeltaAction::Priority {
                priority: Priority::High,
            },
            "priority",
        ),
        (
            archive::DeltaAction::RelatedAdd {
                target: "NASK-rel001".to_string(),
            },
            "related_add",
        ),
        (
            archive::DeltaAction::RelatedRemove {
                target: "NASK-rel001".to_string(),
            },
            "related_remove",
        ),
        (
            archive::DeltaAction::SupersedesAdd {
                target: "NASK-sup001".to_string(),
            },
            "supersedes_add",
        ),
        (
            archive::DeltaAction::SupersedesRemove {
                target: "NASK-sup001".to_string(),
            },
            "supersedes_remove",
        ),
        (
            archive::DeltaAction::StatusEvent {
                status: IssueStatus::Review,
            },
            "status_event",
        ),
    ];
    for (action, wire) in cases {
        let line = delta_fn(&action, "NASK-base01", "2026-08-05T01:00:00Z");
        assert!(
            line.contains(&format!(r#""action":"{wire}""#)),
            "wire name {wire}: {line}"
        );
        let parsed =
            archive::parse_archive_record("<test>", 1, &line).expect("delta line parses back");
        match parsed {
            archive::ParsedRecord::Delta(record) => assert_eq!(record.action, action),
            other @ archive::ParsedRecord::Snapshot(_) => {
                panic!("expected a delta record: {other:?}")
            }
        }
    }
}

#[test]
fn fold_equivalence_labels_delta_matches_the_mutator_record() {
    let vault = temp_vault("delta-golden-labels");
    let base = create_and_close(&vault, "Labels golden", "done");
    let mut expected = base.clone();
    expected
        .add_label("urgent", "2026-08-05T01:00:00Z")
        .unwrap();
    expected.add_label("core", "2026-08-05T01:00:00Z").unwrap();
    expected
        .remove_label("urgent", "2026-08-05T02:00:00Z")
        .unwrap();

    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::Labels {
                add: vec!["urgent".to_string(), "core".to_string()],
                remove: Vec::new(),
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
        delta_fn(
            &archive::DeltaAction::Labels {
                add: Vec::new(),
                remove: vec!["urgent".to_string()],
            },
            &base.id,
            "2026-08-05T02:00:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, expected);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fold_equivalence_priority_delta_matches_the_mutator_record() {
    let vault = temp_vault("delta-golden-priority");
    let base = create_and_close(&vault, "Priority golden", "done");
    let mut expected = base.clone();
    expected.set_priority(Priority::High, "2026-08-05T01:00:00Z");

    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::Priority {
                priority: Priority::High,
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, expected);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fold_equivalence_related_deltas_are_membership_edits() {
    let vault = temp_vault("delta-golden-related");
    let base = create_and_close(&vault, "Related golden", "done");
    let mut expected = base.clone();
    expected.related_issues.push("NASK-rel001".to_string());
    expected.updated_at = "2026-08-05T01:00:00Z".to_string();

    let lines = vec![
        archive::archive_line(&base).unwrap(),
        // A duplicate add is an idempotent membership no-op.
        delta_fn(
            &archive::DeltaAction::RelatedAdd {
                target: "NASK-rel001".to_string(),
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
        delta_fn(
            &archive::DeltaAction::RelatedAdd {
                target: "NASK-rel001".to_string(),
            },
            &base.id,
            "2026-08-05T01:30:00Z",
        ),
        // A remove of an id that is not linked is tolerated as a no-op.
        delta_fn(
            &archive::DeltaAction::RelatedRemove {
                target: "NASK-missing".to_string(),
            },
            &base.id,
            "2026-08-05T01:45:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded.related_issues, expected.related_issues);
    assert!(
        folded.history == expected.history,
        "membership edits record no history entry: {:?}",
        folded.history
    );
    assert_eq!(folded.updated_at, "2026-08-05T01:45:00Z");

    let mut removed = folded;
    removed.related_issues.clear();
    removed.updated_at = "2026-08-05T02:00:00Z".to_string();
    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::RelatedAdd {
                target: "NASK-rel001".to_string(),
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
        delta_fn(
            &archive::DeltaAction::RelatedRemove {
                target: "NASK-rel001".to_string(),
            },
            &base.id,
            "2026-08-05T02:00:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, removed);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fold_equivalence_supersedes_deltas_match_the_links_seam() {
    let vault = temp_vault("delta-golden-supersedes");
    let base = create_and_close(&vault, "Supersedes golden", "done");
    let mut expected = base.clone();
    expected.supersedes.push("NASK-sup001".to_string());
    expected.updated_at = "2026-08-05T01:00:00Z".to_string();
    expected
        .history
        .push("2026-08-05T01:00:00Z supersedes: NASK-sup001".to_string());

    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::SupersedesAdd {
                target: "NASK-sup001".to_string(),
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, expected);

    let mut removed = folded;
    removed.supersedes.clear();
    removed.updated_at = "2026-08-05T02:00:00Z".to_string();
    removed
        .history
        .push("2026-08-05T02:00:00Z supersedes: -NASK-sup001".to_string());
    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::SupersedesAdd {
                target: "NASK-sup001".to_string(),
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
        delta_fn(
            &archive::DeltaAction::SupersedesRemove {
                target: "NASK-sup001".to_string(),
            },
            &base.id,
            "2026-08-05T02:00:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, removed);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fold_equivalence_status_event_delta_matches_the_mutator_record() {
    let vault = temp_vault("delta-golden-status");
    let mut base = nask_core::issue::create_issue(&vault, "Status golden", Some("body")).unwrap();
    base.set_status(IssueStatus::Blocked, "2026-08-04T10:00:00Z")
        .unwrap();
    let mut expected = base.clone();
    expected
        .set_status(IssueStatus::Review, "2026-08-05T01:00:00Z")
        .unwrap();

    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::StatusEvent {
                status: IssueStatus::Review,
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
    ];
    write_log(&vault, "closed.jsonl", &lines);
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, expected);
    fs::remove_dir_all(&vault.root).ok();
}

/// The version token of the effective archived record for `id`.
fn archived_version(vault: &Vault, id: &str) -> String {
    nask_core::issue::read_issue(vault, id).unwrap().version()
}

#[test]
fn archived_label_edit_appends_one_labels_delta() {
    let vault = temp_vault("archived-label-delta");
    let closed = create_and_close(&vault, "Label delta", "done");
    let token = archived_version(&vault, &closed.id);
    let mut issue = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    issue.add_label("urgent", "2026-08-05T01:00:00Z").unwrap();
    issue.add_label("core", "2026-08-05T01:00:00Z").unwrap();
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"labels""#),
        "label edit must append a labels delta: {line}"
    );
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", closed.id, closed.slug))
            .exists(),
        "the record stays archived"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert_eq!(folded, issue, "the delta folds to the mutated record");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_priority_edit_appends_one_priority_delta() {
    let vault = temp_vault("archived-priority-delta");
    let closed = create_and_close(&vault, "Priority delta", "done");
    let token = archived_version(&vault, &closed.id);
    let mut issue = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    issue.set_priority(Priority::High, "2026-08-05T01:00:00Z");
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"priority""#),
        "priority edit must append a priority delta: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert_eq!(folded, issue, "the delta folds to the mutated record");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_related_edits_append_one_related_delta_each() {
    let vault = temp_vault("archived-related-delta");
    let closed = create_and_close(&vault, "Related delta", "done");

    let token = archived_version(&vault, &closed.id);
    let mut issue = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    issue.related_issues.push("NASK-rel001".to_string());
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"related_add""#),
        "related edit must append a related_add delta: {line}"
    );
    assert_eq!(
        archive::read_archived(&vault, &closed.id).unwrap().unwrap(),
        issue
    );

    let token = archived_version(&vault, &closed.id);
    let mut issue = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    issue.related_issues.clear();
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 3, "one delta line appended: {text}");
    let line = text.lines().nth(2).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"related_remove""#),
        "related edit must append a related_remove delta: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert_eq!(folded, issue);
    assert_eq!(folded.related_issues, Vec::<String>::new());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_supersedes_edits_append_one_supersedes_delta_each() {
    let vault = temp_vault("archived-supersedes-delta");
    let closed = create_and_close(&vault, "Supersedes delta", "done");
    let target = nask_core::issue::create_issue(&vault, "Supersedes target", None).unwrap();

    let token = archived_version(&vault, &closed.id);
    let out = nask_core::links::issue_supersedes_add(&vault, &closed.id, &target.id, &token)
        .expect("supersedes add on the archived record");
    assert!(out.changed);
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"supersedes_add""#),
        "supersedes add must append a supersedes_add delta: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert!(
        folded.supersedes.contains(&target.id),
        "{:?}",
        folded.supersedes
    );
    assert!(
        folded
            .history
            .iter()
            .any(|entry| entry.ends_with(&format!("supersedes: {}", target.id))),
        "history entry from the links seam: {:?}",
        folded.history
    );

    let token = archived_version(&vault, &closed.id);
    let out = nask_core::links::issue_supersedes_remove(&vault, &closed.id, &target.id, &token)
        .expect("supersedes remove on the archived record");
    assert!(out.changed);
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 3, "one delta line appended: {text}");
    let line = text.lines().nth(2).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"supersedes_remove""#),
        "supersedes remove must append a supersedes_remove delta: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert!(folded.supersedes.is_empty(), "{:?}", folded.supersedes);
    assert!(
        folded
            .history
            .iter()
            .any(|entry| entry.ends_with(&format!("supersedes: -{}", target.id))),
        "history entry from the links seam: {:?}",
        folded.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_status_edit_appends_one_status_event_delta() {
    let vault = temp_vault("archived-status-delta");
    set_archive_config(&vault, "archive:\n  archive_statuses: [deferred, review]");
    let mut issue = nask_core::issue::create_issue(&vault, "Status delta", Some("body")).unwrap();
    issue
        .set_status(IssueStatus::Deferred, "2026-08-04T10:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let token = archived_version(&vault, &issue.id);
    let mut issue = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    issue
        .set_status(IssueStatus::Review, "2026-08-05T01:00:00Z")
        .unwrap();
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"status_event""#),
        "status edit must append a status_event delta: {line}"
    );
    let folded = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert_eq!(folded, issue, "the delta folds to the mutated record");
    assert_eq!(folded.status, IssueStatus::Review);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_multi_field_edit_appends_one_delta_per_action() {
    let vault = temp_vault("archived-multi-delta");
    set_archive_config(&vault, "archive:\n  archive_statuses: [deferred, review]");
    let mut issue = nask_core::issue::create_issue(&vault, "Multi delta", Some("body")).unwrap();
    issue
        .set_status(IssueStatus::Deferred, "2026-08-04T10:00:00Z")
        .unwrap();
    issue.add_label("keep", "2026-08-04T10:00:00Z").unwrap();
    issue.add_label("drop", "2026-08-04T10:00:00Z").unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let token = archived_version(&vault, &issue.id);
    let mut issue = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    let now = "2026-08-05T01:00:00Z";
    issue.set_status(IssueStatus::Review, now).unwrap();
    issue.set_priority(Priority::Medium, now);
    issue.add_label("urgent", now).unwrap();
    issue.remove_label("drop", now).unwrap();
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(
        text.lines().count(),
        4,
        "one delta line per action, appended atomically: {text}"
    );
    let actions: Vec<&str> = text
        .lines()
        .skip(1)
        .map(|line| {
            assert!(line.contains(r#""kind":"delta""#), "{line}");
            if line.contains(r#""action":"status_event""#) {
                "status_event"
            } else if line.contains(r#""action":"priority""#) {
                "priority"
            } else if line.contains(r#""action":"labels""#) {
                "labels"
            } else {
                panic!("unexpected delta line: {line}");
            }
        })
        .collect();
    assert_eq!(actions, vec!["status_event", "priority", "labels"]);
    let folded = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert_eq!(
        folded, issue,
        "the chained deltas fold to the mutated record"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_edit_outside_the_delta_vocabulary_re_snapshots() {
    let vault = temp_vault("archived-fallback-delta");
    let closed = create_and_close(&vault, "Fallback delta", "done");
    let token = archived_version(&vault, &closed.id);
    let mut issue = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    issue.title = "Renamed outside the vocabulary".to_string();
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one record appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"snapshot""#),
        "a change with no delta action re-snapshots: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert_eq!(folded, issue);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_body_edit_keeps_the_full_snapshot() {
    let vault = temp_vault("archived-body-snapshot");
    let closed = create_and_close(&vault, "Body snapshot", "done");
    let token = archived_version(&vault, &closed.id);
    let mut issue = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    issue
        .set_body("rewritten body", "2026-08-05T01:00:00Z", true)
        .unwrap();
    nask_core::issue::write_issue_checked(&vault, &issue, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one record appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"snapshot""#),
        "a body edit stays on the snapshot path: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert_eq!(folded, issue);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_archived_emits_a_delta_for_a_vocabulary_change() {
    let vault = temp_vault("write-archived-delta");
    let closed = create_and_close(&vault, "Write archived delta", "done");
    let mut record = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    record
        .add_label("via-write-archived", "2026-08-05T01:00:00Z")
        .unwrap();
    archive::write_archived(&vault, &record).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"labels""#),
        "record-level write emits a labels delta: {line}"
    );
    let folded = archive::read_archived(&vault, &closed.id).unwrap().unwrap();
    assert_eq!(folded, record);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_delta_append_crossing_the_bound_seals_and_preserves_the_effective_record() {
    let vault = temp_vault("delta-seal");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let mut issue = nask_core::issue::create_issue(&vault, "Seal delta", Some("body")).unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    // Grow the body so the snapshot line lands just under the 4096-byte
    // bound: the following delta append is the write that crosses it.
    let base_len = archive::archive_line(&issue).unwrap().len();
    let pad = 3999 - base_len;
    issue.body = format!("body{}", "x".repeat(pad));
    assert_eq!(archive::archive_line(&issue).unwrap().len() + 1, 4000);
    let id = issue.id.clone();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    assert_eq!(
        closed_files(&vault).len(),
        1,
        "the snapshot alone fits the bound"
    );

    let token = archived_version(&vault, &id);
    let mut edited = nask_core::issue::read_issue(&vault, &id).unwrap();
    edited.add_label("sealed", "2026-08-05T01:00:00Z").unwrap();
    nask_core::issue::write_issue_checked(&vault, &edited, &token).unwrap();

    let files = closed_files(&vault);
    assert!(
        files.len() > 1,
        "the delta append must trigger a seal: {files:?}"
    );
    let current = files.last().unwrap();
    let current_text = fs::read_to_string(current).unwrap();
    assert!(
        current_text.contains(r#""kind":"delta""#) && current_text.contains(r#""action":"labels""#),
        "the delta lands in the current file: {current_text}"
    );
    let folded = archive::read_archived(&vault, &id).unwrap().unwrap();
    assert_eq!(folded, edited, "the seal preserves the effective record");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_reverse_order_multi_label_removal_appends_one_labels_delta() {
    let vault = temp_vault("archived-label-remove-order");
    let mut issue =
        nask_core::issue::create_issue(&vault, "Remove order", Some("body text")).unwrap();
    issue.add_label("m1", "2026-08-04T10:00:00Z").unwrap();
    issue.add_label("m2", "2026-08-04T10:00:00Z").unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let token = archived_version(&vault, &issue.id);
    let mut edited = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    let now = "2026-08-05T01:00:00Z";
    edited.remove_label("m2", now).unwrap();
    edited.remove_label("m1", now).unwrap();
    nask_core::issue::write_issue_checked(&vault, &edited, &token).unwrap();

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one labels delta appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"labels""#),
        "the reverse-order removal appends a labels delta: {line}"
    );
    assert!(
        line.contains(r#""remove":["m2","m1"]"#),
        "the removal order follows the caller's history order: {line}"
    );
    let folded = archive::read_archived(&vault, &issue.id).unwrap().unwrap();
    assert_eq!(folded, edited, "the delta folds to the mutated record");
    assert_eq!(folded.labels, Vec::<String>::new());
    fs::remove_dir_all(&vault.root).ok();
}

/// Labels that share a long prefix so the fold and diff membership compares
/// are not short-circuited by an early byte difference.
fn long_labels(prefix: &str, count: usize) -> Vec<String> {
    let stem = "x".repeat(40);
    (0..count)
        .map(|index| format!("{stem}{prefix}-{index:05}"))
        .collect()
}

#[test]
fn large_labels_delta_folds_in_linear_time() {
    let vault = temp_vault("delta-labels-scale");
    let base = create_and_close(&vault, "Label scale", "done");
    let count = 50_000;
    let labels = long_labels("label", count);
    let lines = vec![
        archive::archive_line(&base).unwrap(),
        delta_fn(
            &archive::DeltaAction::Labels {
                add: labels.clone(),
                remove: Vec::new(),
            },
            &base.id,
            "2026-08-05T01:00:00Z",
        ),
        delta_fn(
            &archive::DeltaAction::Labels {
                add: Vec::new(),
                remove: labels,
            },
            &base.id,
            "2026-08-05T02:00:00Z",
        ),
    ];
    write_archive_lines(&vault, "closed.jsonl", &lines);

    let started = std::time::Instant::now();
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    let elapsed = started.elapsed();
    assert_eq!(folded.labels, Vec::<String>::new());
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "folding 2x{count} labels must stay linear, took {elapsed:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn large_labels_diff_emits_one_delta_in_linear_time() {
    let vault = temp_vault("delta-labels-diff-scale");
    let count = 20_000;
    let at = "2026-08-05T03:00:00Z";
    let old_labels = long_labels("old", count);
    let new_labels = long_labels("new", count);

    let mut base =
        nask_core::issue::create_issue(&vault, "Label diff scale", Some("body text")).unwrap();
    base.labels = old_labels.clone();
    base.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &base).unwrap();

    let mut after = base.clone();
    after.labels = new_labels.clone();
    after.updated_at = at.to_string();
    for label in &new_labels {
        after.history.push(format!("{at} label: +{label}"));
    }
    for label in &old_labels {
        after.history.push(format!("{at} label: -{label}"));
    }

    let started = std::time::Instant::now();
    archive::write_archived(&vault, &after).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "deriving a 2x{count}-label delta must stay linear, took {elapsed:?}"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "one labels delta appended");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"labels""#),
        "the large diff emits one labels delta: {line:.200}"
    );
    let folded = archive::read_archived(&vault, &base.id).unwrap().unwrap();
    assert_eq!(folded, after, "the derived delta folds to the new record");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_id_lookup_reads_hand_written_escaped_and_reordered_ids() {
    let vault = temp_vault("archive-id-prefilter");
    let first = nask_core::issue::create_issue(&vault, "Reordered id line", Some("body")).unwrap();
    let second = nask_core::issue::create_issue(&vault, "Escaped id line", Some("body")).unwrap();

    let canonical_first = archive::archive_line(&first).unwrap();
    let value: serde_json::Value = serde_json::from_str(&canonical_first).unwrap();
    let object = value.as_object().unwrap();
    let mut reversed = serde_json::Map::new();
    for key in object.keys().rev() {
        reversed.insert(key.clone(), object[key].clone());
    }
    let reordered = serde_json::to_string(&serde_json::Value::Object(reversed)).unwrap();
    assert!(
        !reordered.starts_with(r#"{"kind":"snapshot","id":"#),
        "reordering the keys moves the id out of the leading position: {reordered}"
    );

    let canonical_second = archive::archive_line(&second).unwrap();
    let escaped_id = format!(
        "\\u{:04x}{}",
        u32::from(second.id.as_bytes()[0]),
        &second.id[1..]
    );
    let escaped = canonical_second.replacen(
        &format!(r#""id":"{}""#, second.id),
        &format!(r#""id":"{escaped_id}""#),
        1,
    );
    assert_ne!(escaped, canonical_second, "the id is escaped in the line");

    fs::create_dir_all(vault.issues_dir().join(".archive")).unwrap();
    write_archive_lines(&vault, "closed.jsonl", &[reordered, escaped]);
    let read_first = archive::read_archived(&vault, &first.id).unwrap().unwrap();
    assert_eq!(read_first.id, first.id);
    assert_eq!(read_first.title, first.title);
    let read_second = archive::read_archived(&vault, &second.id).unwrap().unwrap();
    assert_eq!(read_second.id, second.id);
    assert_eq!(read_second.title, second.title);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Folding a 100k-line archive must stay bounded: the delta vocabulary adds
// only a small fold branch to the same linear pass as the all-snapshot
// fold — the ±30% budget versus the all-snapshot walk. The fixture is
// synthesized IN the test into a temp dir OUTSIDE the repo tree (no
// artifacts in-repo); the assertion is a generous absolute budget plus a
// loose relative guard against the all-snapshot walk on the same machine,
// so CI variance is absorbed while a real regression (the fold degrading
// to something quadratic, e.g.) trips.
// ---------------------------------------------------------------------------

/// A synthetic closed issue record for the scale fixture.
fn scale_issue(id: &str, slug: &str, n: u64) -> nask_core::issue::Issue {
    nask_core::issue::Issue {
        id: id.to_string(),
        title: "perf".to_string(),
        r#type: "task".to_string(),
        parent: None,
        project: None,
        status: IssueStatus::Closed,
        priority: Priority::PriorityUnassigned,
        labels: vec!["a".to_string()],
        created_at: "2026-08-01T00:00:00Z".to_string(),
        updated_at: "2026-08-02T00:00:00Z".to_string(),
        body: format!("body text {n}"),
        history: vec!["2026-08-01T00:00:00Z closed: x".to_string()],
        subtasks: Vec::new(),
        related_issues: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        comments: Vec::new(),
        slug: slug.to_string(),
        linked_commits: None,
        extra: serde_yaml::Mapping::default(),
    }
}

#[test]
fn fold_100k_line_archive_stays_within_perf_budget() {
    let dir = nask_core::test_support::scratch_path(format!("nask-perf-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    let archive_dir = vault.issues_dir().join(".archive");
    fs::create_dir_all(&archive_dir).unwrap();
    let path = archive_dir.join("closed.jsonl");

    // 100k all-snapshot lines — the all-snapshot fold class (parse +
    // last-wins map insert). This is the baseline the delta vocabulary
    // must stay within ±30% of.
    let all_snapshot: Vec<String> = (0..100_000)
        .map(|i| {
            let id = format!("NASK-p{i}");
            archive::archive_line(&scale_issue(&id, &format!("s{i}"), i)).unwrap()
        })
        .collect();
    fs::write(&path, all_snapshot.join("\n") + "\n").unwrap();
    let start = std::time::Instant::now();
    let items = archive::closed_effective_records(&vault).unwrap();
    let snapshot_elapsed = start.elapsed();
    assert_eq!(items.len(), 100_000, "all-snapshot fold must keep every id");

    // 100k mixed lines: 25k issues x (snapshot + 3 deltas) — the
    // bounded-growth shape.
    let mut mixed = String::new();
    for i in 0..25_000 {
        let id = format!("NASK-m{i}");
        mixed.push_str(&archive::archive_line(&scale_issue(&id, &format!("s{i}"), i)).unwrap());
        mixed.push('\n');
        mixed.push_str(
            &archive::delta_line(
                &id,
                "2026-08-03T00:00:00Z",
                &archive::DeltaAction::CommentAdd {
                    body: "c".to_string(),
                    author: "a".to_string(),
                    reply_to: None,
                },
            )
            .unwrap(),
        );
        mixed.push('\n');
        mixed.push_str(
            &archive::delta_line(
                &id,
                "2026-08-03T01:00:00Z",
                &archive::DeltaAction::SubtaskSet {
                    index: 1,
                    done: true,
                    reason: None,
                    actor: None,
                },
            )
            .unwrap(),
        );
        mixed.push('\n');
        mixed.push_str(
            &archive::delta_line(
                &id,
                "2026-08-03T02:00:00Z",
                &archive::DeltaAction::HistoryAppend {
                    text: "note: x".to_string(),
                },
            )
            .unwrap(),
        );
        mixed.push('\n');
    }
    fs::write(&path, mixed).unwrap();
    let start = std::time::Instant::now();
    let folded = archive::closed_effective_records(&vault).unwrap();
    let mixed_elapsed = start.elapsed();
    assert_eq!(
        folded.len(),
        25_000,
        "25k effective records from 100k mixed lines"
    );
    // Fold correctness spot-check: the 3 deltas applied to the base.
    let probe = folded
        .iter()
        .find(|item| item.id == "NASK-m0")
        .expect("probe id folds");
    assert!(probe.comments.iter().any(|c| c.body == "c"), "{probe:?}");
    assert!(probe.subtasks.first().is_some_and(|s| s.done), "{probe:?}");
    assert!(
        probe.history.iter().any(|h| h.ends_with("note: x")),
        "{probe:?}"
    );

    // Perf bounds: generous absolute budget (debug builds are slow, CI is
    // loaded) plus a loose relative guard: the delta fold adds only a
    // small branch over the same linear pass (measured ≈+3%; bound 3x to
    // absorb timer/load noise while catching a real quadratic regression).
    assert!(
        mixed_elapsed.as_secs_f64() < 10.0,
        "100k mixed fold exceeded 10s (scaled from measured ~1.5s): {mixed_elapsed:?}"
    );
    assert!(
        mixed_elapsed <= snapshot_elapsed.mul_f64(3.0),
        "delta fold too far off the all-snapshot baseline: snap={snapshot_elapsed:?} mixed={mixed_elapsed:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The unified element-op archived RMW must be ONE per-archive-path critical
// section, the same span discipline as the archive mutator family. If
// edit_elements_issue reads the archived record OUTSIDE the flock
// (read_issue → read_archived) and only the final write_archived append
// holds it, two processes can derive corrected records from the same stale
// snapshot and both report success — one comment silently lost. The locked
// read makes the second batch's read happen under the flock after the
// first append, so its token is stale and it is rejected loudly instead of
// silently dropping the other's change: the number of effective comments
// must equal the number of successful batches.
// ---------------------------------------------------------------------------

#[test]
fn concurrent_unified_comment_adds_on_archived_issue_do_not_silently_lose_a_comment() {
    let vault = temp_vault("concurrent-unified-comment");
    let issue = create_and_close(&vault, "Concurrent unified base", "closed");
    // One version token fetched up front (the caller's read-ahead token):
    // both racers present the SAME token, so whichever commits first makes
    // the other's read stale — no silent overwrite may follow.
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .expect("read archived")
        .version();

    let barrier = Arc::new(Barrier::new(3));
    let make_racer = |vault_root: std::path::PathBuf,
                      id: String,
                      body: String,
                      token: String,
                      barrier: Arc<Barrier>| {
        std::thread::spawn(move || {
            let vault = Vault::discover(&vault_root).expect("discover vault");
            barrier.wait();
            nask_core::unified::edit_elements(
                &vault,
                &id,
                &token,
                &[nask_core::element_ops::ElementOp::CommentAdd(
                    nask_core::element_ops::CommentAddOp {
                        body,
                        reply_to: None,
                    },
                )],
                false,
                false,
            )
            .is_ok()
        })
    };
    let t1 = make_racer(
        vault.root.clone(),
        issue.id.clone(),
        "unified-comment-a".to_string(),
        token.clone(),
        barrier.clone(),
    );
    let t2 = make_racer(
        vault.root.clone(),
        issue.id.clone(),
        "unified-comment-b".to_string(),
        token,
        barrier.clone(),
    );
    barrier.wait();
    let ok_a = t1.join().expect("racer one");
    let ok_b = t2.join().expect("racer two");
    let successes = usize::from(ok_a) + usize::from(ok_b);

    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("folded");
    assert_eq!(
        effective.comments.len(),
        successes,
        "every successful batch must survive (no silent lost update): comments={:?} successes={successes}",
        effective.comments
    );
    assert!(
        successes >= 1,
        "at least one racer must land (the lock serializes; the loser is a loud stale rejection, never a silent drop)"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Compaction perf: compacting a 250k-line mixed log in debug must stay
/// bounded (1M lines under 5s single-threaded is the release-build target;
/// this debug-scale test binds the absolute wall clock on a loaded CI
/// runner while still exercising the O(file) rewrite). The fixture is
/// synthesized IN the test into a temp dir OUTSIDE the repo; the timer
/// starts AFTER the fixture is written (only the compaction is timed).
#[test]
fn compact_250k_line_archive_stays_within_perf_budget() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-perf-compact-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    let archive_dir = vault.issues_dir().join(".archive");
    fs::create_dir_all(&archive_dir).unwrap();
    let path = archive_dir.join("closed.jsonl");

    let mut out = String::new();
    for i in 0..62_500 {
        let id = format!("NASK-q{i}");
        out.push_str(&archive::archive_line(&scale_issue(&id, &format!("s{i}"), i)).unwrap());
        out.push('\n');
        for k in 0..3 {
            out.push_str(
                &archive::delta_line(
                    &id,
                    "2026-08-03T00:00:00Z",
                    &archive::DeltaAction::HistoryAppend {
                        text: format!("scale note {k}"),
                    },
                )
                .unwrap(),
            );
            out.push('\n');
        }
    }
    fs::write(&path, out).unwrap();

    let start = std::time::Instant::now();
    let reports = compact_global_log(&vault);
    let elapsed = start.elapsed();
    assert!(
        reports.is_empty(),
        "a canonical log compacts to itself: {reports:?}"
    );
    // Discriminating: the retained records still fold to the same count.
    assert_eq!(
        archive::closed_effective_records(&vault).unwrap().len(),
        62_500
    );
    // Generous absolute debug budget (measured ≈3s; 5x headroom absorbs a
    // loaded CI runner, a real regression to a quadratic pass trips).
    assert!(
        elapsed.as_secs_f64() < 15.0,
        "250k mixed compaction exceeded 15s debug (measured ~3s): {elapsed:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Delegated supersedes/line ops on ARCHIVED targets must not re-enter the
// held archive flock (nested-ex self-deadlock). The archived element-op
// guard is owned by the struct path; delegated seams (supersedes, line
// edits) are self-locking complete RMWs that run alone. A nested re-entry
// deadlocks deterministically; the repros use a bounded spawn +
// recv_timeout so a deadlock FAILS the test instead of hanging the suite.
// ---------------------------------------------------------------------------

/// Run the closure on its own thread and assert it completes within a
/// deadline (a nested flock self-deadlock blocks forever → timeout fail).
fn assert_completes_within<F>(what: &str, within: std::time::Duration, f: F)
where
    F: FnOnce() -> bool + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let ok = f();
        let _ = tx.send(ok);
    });
    if let Ok(ok) = rx.recv_timeout(within) {
        assert!(ok, "{what} must succeed");
    } else {
        // Deadlocked (or far too slow): the thread leaks blocked on the
        // nested flock, but the test binary continues to other (distinct
        // vault) tests and the process exit reaps it.
        let _ = handle;
        panic!("{what} timed out: nested archive-flock acquire (self-deadlock)");
    }
}

#[test]
fn archived_supersedes_element_op_does_not_deadlock_on_the_archive_flock() {
    let vault = temp_vault("legacy-supersedes");
    let issue = create_and_close(&vault, "Supersedes me", "closed");
    let other = create_and_close(&vault, "Superseded target", "closed");
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();

    let root = vault.root.clone();
    let id = issue.id.clone();
    let target = other.id.clone();
    assert_completes_within(
        "archived supersedes_add",
        std::time::Duration::from_secs(15),
        move || {
            let v = Vault::discover(&root).unwrap();
            nask_core::unified::edit_elements(
                &v,
                &id,
                &token,
                &[nask_core::element_ops::ElementOp::SupersedesAdd(
                    nask_core::element_ops::SupersedesAddOp { target },
                )],
                false,
                false,
            )
            .is_ok()
        },
    );
    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("folded");
    assert!(
        effective.supersedes.iter().any(|s| s == &other.id),
        "supersedes edge must be folded: {:?}",
        effective.supersedes
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_line_insert_element_op_does_not_deadlock_on_the_archive_flock() {
    let vault = temp_vault("legacy-line");
    let issue = create_and_close(&vault, "Line me", "closed");
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();

    let root = vault.root.clone();
    let id = issue.id.clone();
    assert_completes_within(
        "archived line_insert",
        std::time::Duration::from_secs(15),
        move || {
            let v = Vault::discover(&root).unwrap();
            nask_core::unified::edit_elements(
                &v,
                &id,
                &token,
                &[nask_core::element_ops::ElementOp::LineInsert(
                    nask_core::element_ops::LineInsertOp {
                        anchor: Some("body text".to_string()),
                        line: None,
                        content: "inserted by line seam".to_string(),
                        before: false,
                    },
                )],
                false,
                false,
            )
            .is_ok()
        },
    );
    // A body-edit line op on an ARCHIVED issue materializes via the batch
    // writer's hybrid-hydration policy (the edited issue is by definition
    // active again — the markdown file exists and markdown wins on read).
    // This test's point is the DEADLOCK (the op re-entering the held
    // archive flock); the landing semantic is the documented materialize.
    let rendered = nask_core::issue::render_issue(
        &nask_core::issue::read_issue(&vault, &issue.id).expect("read after materialize"),
    );
    assert!(
        rendered.contains("inserted by line seam"),
        "line insert must land (materialized or archived): {rendered}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// trash.jsonl stays FULL-SNAPSHOT-ONLY and the delta machinery skips
// trash: no mutation may touch a trash record at all — deletion is
// terminal (restore is the reversal) — so "trash mutations are snapshots"
// is subsumed by "trash mutations are refused". The delta machinery's
// trash skip stays as defense.
// ---------------------------------------------------------------------------

#[test]
fn trashed_archive_mutations_are_refused_and_append_nothing() {
    let vault = temp_vault("trash-mutations-refused");
    let issue = nask_core::issue::create_issue(&vault, "Trash me", None).unwrap();
    let id = issue.id;
    nask_core::issue::delete_issue(&vault, &id).expect("delete trashes the issue");
    // Sanity: the snapshot landed in trash.jsonl.
    let before = archive_text(&vault, "trash.jsonl");
    assert!(before.contains(&id), "trash snapshot present: {before}");
    assert_eq!(before.lines().count(), 1);

    // A mutation on a trashed id refuses loudly (no snapshot, no delta —
    // nothing appended).
    let error = archive::archive_comment_add(
        &vault,
        &id,
        "comment on trash",
        "alice",
        "2026-09-07T00:00:00Z",
        None,
    )
    .expect_err("comment add on a trashed issue must refuse");
    assert!(
        error.to_string().contains("trashed"),
        "the refusal is loud: {error}"
    );

    let text = archive_text(&vault, "trash.jsonl");
    assert_eq!(text.lines().count(), 1, "nothing appended: {text}");
    assert!(
        !text.contains(r#""kind":"delta""#),
        "trash stays full-snapshot-only (RO-4): {text}"
    );
    let effective = archive::read_archived(&vault, &id)
        .unwrap()
        .expect("trashed record resolves");
    assert!(
        effective.comments.is_empty(),
        "the deleted record is untouched: {effective:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// archived supersedes and the delete-archived chain read+validate OUTSIDE
// the archive flock and append WITHOUT an under-lock re-read/revalidate — a
// concurrent archive mutator's write inside the window is silently
// clobbered (last-line-wins on the stale record, neither party errors).
// Both repros race a two-thread barrier, bounded by a deadline; the
// assertion is the no-silent-lost-update property: the concurrent comment
// must survive the archived fold either way.
// ---------------------------------------------------------------------------

/// Barrier-synced start + deadline-bound join for a racer thread.
fn spawn_racer<T, F>(
    root: std::path::PathBuf,
    barrier: Arc<Barrier>,
    what: &'static str,
    f: F,
) -> std::thread::JoinHandle<Result<T, String>>
where
    F: FnOnce(&Vault) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    let _ = what;
    std::thread::spawn(move || {
        let v = Vault::discover(&root).map_err(|e| format!("discover: {e}"))?;
        barrier.wait();
        f(&v)
    })
}

/// Join a racer within a deadline; a hang (deadlock) fails the test loudly
/// instead of blocking the suite.
fn join_within<T>(handle: std::thread::JoinHandle<T>, what: &str, within: std::time::Duration) -> T
where
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    let sentinel = std::thread::spawn(move || {
        let value = handle.join().expect("racer panicked");
        let _ = tx.send(value);
    });
    if let Ok(value) = rx.recv_timeout(within) {
        value
    } else {
        let _ = sentinel;
        panic!("{what} timed out (deadlock?): the archive chain must complete");
    }
}

#[test]
fn concurrent_archived_supersedes_and_comment_do_not_lose_the_comment() {
    let vault = temp_vault("archive-supersedes");
    let issue = create_and_close(&vault, "archive supersedes base", "closed");
    let other = create_and_close(&vault, "archive target", "closed");
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();
    let barrier = Arc::new(Barrier::new(3));

    // T1: supersedes_add on the archived id with the read-ahead token.
    // T2: a complete locked RMW (comment add) racing it.
    let id = issue.id.clone();
    let target = other.id;
    // T1 drives the supersedes CHAIN directly (links::issue_supersedes_add
    // -> write_issue_checked -> materialize -> compact_on_close) so the
    // race targets the real window [outer preflight read .. archive append]
    // instead of being masked by the unified entry's slow preamble.
    let t1 = spawn_racer(
        vault.root.clone(),
        barrier.clone(),
        "supersedes",
        move |v| {
            nask_core::links::issue_supersedes_add(v, &id, &target, &token)
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    );
    let id2 = issue.id.clone();
    let t2 = spawn_racer(vault.root.clone(), barrier.clone(), "comment", move |v| {
        archive::archive_comment_add(
            v,
            &id2,
            "archive-concurrent-comment",
            "alice",
            "2026-09-07T00:00:00Z",
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    });
    barrier.wait();
    let ok1 = join_within(
        t1,
        "archive supersedes racer",
        std::time::Duration::from_secs(15),
    )
    .is_ok();
    let ok2 = join_within(
        t2,
        "archive comment racer",
        std::time::Duration::from_secs(15),
    )
    .is_ok();

    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("folded archive record");
    assert!(
        effective
            .comments
            .iter()
            .any(|c| c.body == "archive-concurrent-comment"),
        "the concurrent comment must never be lost to a stale supersedes write: {:?}",
        effective.comments
    );
    assert!(ok1 || ok2, "at least one racer must complete");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_archived_delete_and_comment_do_not_lose_the_comment() {
    // A delete racing a comment add. The comment must never be silently
    // applied to the DELETED record — if the delete wins the lock the
    // comment add refuses loudly (trashed); if the comment wins it
    // survives in the record the delete copies to trash.
    let vault = temp_vault("archive-delete");
    let issue = create_and_close(&vault, "archive delete base", "closed");
    let barrier = Arc::new(Barrier::new(3));

    let id1 = issue.id.clone();
    let t1 = spawn_racer(vault.root.clone(), barrier.clone(), "delete", move |v| {
        nask_core::issue::delete_issue(v, &id1)
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    let id2 = issue.id.clone();
    let t2 = spawn_racer(
        vault.root.clone(),
        barrier.clone(),
        "delete-comment",
        move |v| {
            archive::archive_comment_add(
                v,
                &id2,
                "archive-delete-comment",
                "bob",
                "2026-09-07T00:00:00Z",
                None,
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        },
    );
    barrier.wait();
    let result1 = join_within(
        t1,
        "archive delete racer",
        std::time::Duration::from_secs(15),
    );
    let result2 = join_within(
        t2,
        "archive delete-comment racer",
        std::time::Duration::from_secs(15),
    );

    // Whatever the interleaving, the comment is either committed BEFORE
    // the delete (and survives in the effective fold) or refused loudly —
    // never silently applied to the deleted record.
    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("resolvable after delete/comment");
    let has_comment = effective
        .comments
        .iter()
        .any(|c| c.body == "archive-delete-comment");
    assert_eq!(
        has_comment,
        result2.is_ok(),
        "a committed comment survives; a refused one never lands: {result2:?}"
    );
    if let Err(message) = result2 {
        assert!(
            message.contains("trashed"),
            "the losing comment add refuses loudly: {message}"
        );
    }
    assert!(
        result1.is_ok() || has_comment,
        "at least one racer must complete"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// A StaleVersion ABORT of the checked materialize re-compaction
// (compact_on_close_checked) deliberately returns before appending — but
// the markdown the writer materialized at issue.rs:1331 stays on disk as a
// DIVERGENT orphan. Reads are live-first, so a later md-lineage mutation
// re-snapshots the orphan through the UNCHECKED compact_on_close fast path,
// and the fold reset (last_record_for: "a later snapshot resets the fold
// chain") silently drops the concurrent record that won the race. The abort
// must remove the just-materialized target under the already-held per-issue
// lock before propagating the error.
//
// The window is SCHEDULING-dependent, so the replay is calibrated in two
// steps:
//
//  * GATED commit. An ungated race is biased against the window: T2's one
//    locked RMW beats T1's much longer pre-write path, so T2 lands before
//    T1's under-lock fold check and T1 refuses WITHOUT materializing
//    (observed 25/25 on a parallel host). The replay therefore releases
//    T2's commit only after the materialization has been observed on
//    disk, which places the commit inside the window by construction.
//  * WIDENED sweep. What remains a race is which side reaches the
//    per-archive-path flock first. The stale-copy sweep between T1's
//    materialization and its checked re-compaction is widened with inert
//    directory entries so T1 is still sweeping when the released commit
//    lands — the flock is T2's to lose. Directories, not markdown: the
//    walk pays a readdir + stat per entry either way, but they leave the
//    issue set (and the archive hard-cap count) untouched.
const SWEEP_SEED_DIRS: u32 = 2000;
// Bounded tolerance for the residual flock race and for a runner that
// deschedules the poll past the materialization: each attempt replays on a
// fresh vault, and the guard below fails loudly when none reaches the
// governed interleaving (a miss is never a silent pass).
const MAX_REPLAY_ATTEMPTS: u32 = 5;
// ---------------------------------------------------------------------------

/// What one gated replay attempt produced. Only [`ReplayOutcome::Aborted`]
/// reaches the abort state — a T2-wins/T1-stale materialize abort with
/// the materialization on disk — and therefore runs the orphan/fold
/// assertions; the other variants are scheduling misses the bounded replay
/// loop absorbs, and the guard names them when the loop is exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplayOutcome {
    /// T2's committed comment won; T1's checked re-compaction aborted with
    /// the stale token; the assertions below ran and held.
    Aborted,
    /// T1's re-compaction reached the archive flock first — no abort.
    CompactionWon,
    /// T1 refused the token before writing any markdown: nothing to assert.
    NeverMaterialized,
    /// T2's comment add itself failed — not the governed interleaving.
    CommentRefused,
    /// An unexpected error shape (named on stderr by the replay).
    Unexpected,
}

/// One 3-party replay of the materialize-abort interleaving on a fresh
/// vault: T1 drives the checked materialize/compact chain
/// (`links::issue_supersedes_add` with a pinned pre-race token), T2 lands
/// a complete locked RMW (`archive_comment_add`), and T3 is the follow-up
/// md-lineage mutation that would re-compact any surviving orphan.
///
/// Two faithfulness controls make the attempt count only as a MATERIALIZE-
/// abort — the state under test — rather than the outer preflight's
/// rejection (which materializes nothing and would pass the orphan
/// assertions vacuously):
///  1. The GATE: T2's commit is released only after the main thread has
///     observed the materialization on disk (a single stat on the exact
///     path T1 materializes to), so the commit lands inside the window by
///     construction rather than racing T1's whole pre-write path.
///  2. The WIDENED sweep: `SWEEP_SEED_DIRS` inert directory entries keep
///     T1's stale-copy sweep running long enough for the released commit
///     to reach the archive flock first.
///
/// Returns the attempt's [`ReplayOutcome`]; the caller replays on a fresh
/// vault unless the governed interleaving (and its assertions) held.
#[expect(
    clippy::too_many_lines,
    reason = "the replay is one end-to-end 3-actor scenario (seed + gate + assertions) that reads as a single checklist"
)]
fn replay_abort_once(name: &str) -> ReplayOutcome {
    let vault = temp_vault(name);
    let issue = create_and_close(&vault, "Stale materialize residue base", "closed");
    let other = create_and_close(&vault, "Stale materialize supersedes target", "closed");
    // Widen T1's materialize → under-lock re-read sweep (see the block
    // comment above): inert directories whose only job is to keep the
    // sweep running while the gated T2 commit lands.
    let widen = vault.issues_dir().join("open").join("sweep-widen");
    for index in 0..SWEEP_SEED_DIRS {
        fs::create_dir_all(widen.join(format!("w-{index:05}"))).unwrap();
    }
    // Pin the fold token BEFORE the race: v1, snapshot-only.
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();
    // The exact path T1's materialization lands on: one stat per poll
    // iteration is the cheap, precise observation the gate needs.
    let materialized_path = nask_core::issue::issue_path_for(
        &vault,
        issue.project.as_deref(),
        IssueStatus::Closed,
        &issue.id,
        &issue.slug,
    );
    let barrier = Arc::new(Barrier::new(3));
    // The gate: T2's commit is released only once the materialization has
    // been observed.
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();

    let id1 = issue.id.clone();
    let target = other.id;
    let token1 = token;
    let t1 = spawn_racer(
        vault.root.clone(),
        barrier.clone(),
        "stale-materialize supersedes",
        move |v| {
            nask_core::links::issue_supersedes_add(v, &id1, &target, &token1)
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    );
    let id2 = issue.id.clone();
    let t2 = spawn_racer(
        vault.root.clone(),
        barrier.clone(),
        "stale-materialize comment",
        move |v| {
            go_rx.recv().map_err(|e| format!("gate: {e}"))?;
            archive::archive_comment_add(
                v,
                &id2,
                "stale-materialize-concurrent-comment",
                "alice",
                "2026-09-08T00:00:00Z",
                None,
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        },
    );
    // Release both racers: T1 drives to its materialization while T2 waits
    // on the gate. Watch the exact materialization path (one stat per
    // iteration) with a deadline only a pathologically slow runner
    // reaches; the gate is released either way, so no attempt can hang.
    barrier.wait();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut materialized = false;
    while std::time::Instant::now() < deadline {
        if materialized_path.exists() {
            materialized = true;
            break;
        }
        std::hint::spin_loop();
    }
    let _ = go_tx.send(());
    let r2 = join_within(
        t2,
        "stale-materialize comment racer",
        std::time::Duration::from_secs(15),
    );
    let r1 = join_within(
        t1,
        "stale-materialize supersedes racer",
        std::time::Duration::from_secs(15),
    );
    let t2_ok = r2.is_ok();
    let t1_stale = r1
        .as_ref()
        .is_err_and(|message| message.to_lowercase().contains("stale version"));
    let outcome = if t2_ok && t1_stale && materialized {
        ReplayOutcome::Aborted
    } else if !t2_ok {
        ReplayOutcome::CommentRefused
    } else if r1.is_ok() {
        // T1's re-compaction won the archive flock: no abort to assert on.
        ReplayOutcome::CompactionWon
    } else if t1_stale {
        // Refused before any markdown was written: nothing to assert on.
        ReplayOutcome::NeverMaterialized
    } else {
        eprintln!("stale-materialize replay: unexpected outcome r1={r1:?} r2={r2:?}");
        ReplayOutcome::Unexpected
    };
    if outcome != ReplayOutcome::Aborted {
        fs::remove_dir_all(&vault.root).ok();
        return outcome;
    }

    // The loud StaleVersion abort must leave NO materialized markdown
    // behind — the fold stays authoritative and the live-first resolver
    // keeps routing follow-ups to the direct-JSON seams.
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue.id).is_err(),
        "a StaleVersion abort must leave no orphan markdown (the divergent \
         materialization resurrects the issue as live and lets a later \
         unchecked re-compaction reset the fold): {}",
        nask_core::issue::find_issue_path(&vault, &issue.id)
            .map_or_default(|p| p.display().to_string())
    );

    // T3: a legitimate md-lineage mutation on the post-abort state. With
    // the orphan removed the resolver routes to the fold (fresh token,
    // checked re-compaction); an orphan left behind would take the
    // unchecked fast path that re-snapshots the orphan lineage and resets
    // the fold.
    let id3 = issue.id.clone();
    let t3_barrier = Arc::new(Barrier::new(2));
    let t3 = spawn_racer(
        vault.root.clone(),
        t3_barrier.clone(),
        "stale-materialize follow-up",
        move |v| {
            let mut current = nask_core::issue::read_issue(v, &id3).map_err(|e| e.to_string())?;
            let fresh = current.version();
            let want = if current.priority == Priority::Low {
                Priority::Medium
            } else {
                Priority::Low
            };
            current.set_priority(want, "2026-09-08T01:00:00Z");
            nask_core::issue::write_issue_checked(v, &current, &fresh)
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    );
    t3_barrier.wait();
    join_within(
        t3,
        "stale-materialize follow-up racer",
        std::time::Duration::from_secs(15),
    )
    .expect("the follow-up md-lineage mutation must succeed post-abort");

    // The fold retains T2's concurrent record — its author received
    // success, so it must never vanish from the effective state.
    let effective = archive::read_archived(&vault, &issue.id)
        .unwrap()
        .expect("folded archive record");
    assert!(
        effective
            .comments
            .iter()
            .any(|c| c.body == "stale-materialize-concurrent-comment"),
        "the concurrent comment must survive the abort and the follow-up \
         re-compaction (fold reset on an orphan snapshot is a silent \
         lost-update): {:?}",
        effective.comments
    );
    fs::remove_dir_all(&vault.root).ok();
    ReplayOutcome::Aborted
}

#[test]
fn stale_materialize_abort_leaves_no_orphan_markdown_and_keeps_the_fold() {
    // Bounded replay: the gate lands the T2-wins/T1-stale interleaving on
    // the first attempt in practice; the loop absorbs the residual
    // flock-race miss, and the guard fails loudly rather than passing
    // vacuously if no attempt reaches the window.
    let mut aborted = false;
    let mut misses = Vec::new();
    for _attempt in 0..MAX_REPLAY_ATTEMPTS {
        match replay_abort_once("stale-materialize-replay") {
            ReplayOutcome::Aborted => {
                aborted = true;
                break;
            }
            miss => misses.push(miss),
        }
    }
    assert!(
        aborted,
        "the gated T2-wins/T1-stale abort window did not reproduce in \
         {MAX_REPLAY_ATTEMPTS} replays ({misses:?}); the guard is \
         non-vacuous: no attempt reached the governed interleaving, so the \
         orphan/fold assertions never ran"
    );
}

// ---------------------------------------------------------------------------
// restore's read → Exists → write span holds NO `lock_issue`, so a delete
// of the just-resurrected file can interleave inside the window, and
// restore's COMPLETE-RMW prune (`remove_trash_record_checked`) cannot
// distinguish the interleaved re-trash from "nothing changed" —
// resurrection is a verbatim rehydration, so the re-trash is
// content-identical. The prune then removes BOTH the live file (the delete
// did) AND the re-trash record (the prune did): the entity ends up in
// NEITHER the live layout NOR the trash log. The restore must hold
// `lock_issue` across the whole RMW (read → Exists → resurrect → prune),
// serializing any concurrent delete behind it (lock order issue→archive
// matches `delete_issue_checked` — no inverse).
// ---------------------------------------------------------------------------

/// Seam-driven scenario: restore is parked (test-only
/// `test_seams::set_restore_prune_barrier`) between the resurrection write
/// and the checked prune; a delete of the just-resurrected file (the SAME
/// cached pre-delete token — verbatim rehydration) is raced into that
/// window. The lock span serializes the delete behind the restore (it
/// blocks on the per-issue lock the restore still holds); without it the
/// delete completes its remove+re-trash before the prune, and the
/// same-version prune consumes the re-trash — the entity reaches the
/// NEITHER state (in neither the live layout nor the trash log). The
/// invariant (live XOR trashed) is asserted after both racers settle.
///
/// Tripwire rationale: a natural race is structurally near-unreachable —
/// restore's prune queues on the trash flock ahead of the delete's
/// compact — so the seam is what
/// makes the window reachable deterministically, turning the invariant
/// into a REAL regression guard: removing or narrowing the lock span fails
/// this test (the delete interleaves, the re-trash lands, the prune
/// consumes it, the entity is lost). Compiled only under debug assertions
/// because the seam (issue.rs `test_seams`) is itself debug-only.
#[test]
#[cfg(debug_assertions)]
fn restore_racing_delete_never_loses_the_entity() {
    let vault = temp_vault("restore-race");
    let issue = nask_core::issue::create_issue(&vault, "restore-race base", None).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    let token = archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record")
        .version();

    // Rendezvous: the restore's seam (parked after the write) + this test's
    // release. Armed BEFORE spawning so the restore never misses it.
    let rendezvous = Arc::new(Barrier::new(2));
    nask_core::issue::test_seams::set_restore_prune_barrier(Arc::clone(&rendezvous));

    let start_restore = Arc::new(Barrier::new(2));
    let id_r = issue.id.clone();
    let t_restore = spawn_racer(
        vault.root.clone(),
        start_restore.clone(),
        "restore",
        move |v| {
            nask_core::issue::restore_issue(v, &id_r)
                .map(|p| p.display().to_string())
                .map_err(|e| e.to_string())
        },
    );
    start_restore.wait();
    // Wait for the resurrection to hit disk: restore wrote the live file
    // and (having reached the seam) is now parked before its prune.
    let id_poll = issue.id.clone();
    let materialized = {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if nask_core::issue::find_issue_path(&vault, &id_poll).is_ok() {
                break true;
            }
            if std::time::Instant::now() > deadline {
                break false;
            }
            std::thread::yield_now();
        }
    };
    if !materialized {
        // The restore errored before writing (nothing parked) — fail loudly
        // without touching the un-arrived rendezvous.
        let _ = join_within(
            t_restore,
            "restore racer (no materialization)",
            std::time::Duration::from_secs(15),
        );
        fs::remove_dir_all(&vault.root).ok();
        panic!("restore must materialize the issue and park at the seam");
    }

    // Race the delete of the just-resurrected file with the SAME cached
    // pre-delete token. `del_done` flips only when the delete FULLY
    // returns: without the lock span that means its re-trash is already
    // appended to the log (before we release the prune); with it the delete
    // blocks on the per-issue lock restore still holds and never flips
    // before the restore's own prune runs.
    let del_done = Arc::new(AtomicBool::new(false));
    let done_racer = Arc::clone(&del_done);
    let start_delete = Arc::new(Barrier::new(2));
    let id_d = issue.id.clone();
    let token_d = token;
    let t_del = spawn_racer(
        vault.root.clone(),
        start_delete.clone(),
        "delete",
        move |v| {
            let result = nask_core::issue::delete_issue_checked(v, &id_d, &token_d)
                .map(|_| ())
                .map_err(|e| e.to_string());
            done_racer.store(true, Ordering::SeqCst);
            result
        },
    );
    start_delete.wait();
    // Give the racing delete time to interleave (without the lock span:
    // complete, so `del_done` flips with the re-trash already in the log)
    // or to block on the issue lock (with it: never flips). Either way the
    // deadline bounds the run; releasing thereafter lets the restore's
    // prune settle.
    let release_deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !del_done.load(Ordering::SeqCst) && std::time::Instant::now() < release_deadline {
        std::thread::yield_now();
    }
    rendezvous.wait(); // release the restore's prune

    let restore_result = join_within(
        t_restore,
        "restore racer",
        std::time::Duration::from_secs(15),
    );
    let del_result = join_within(t_del, "delete racer", std::time::Duration::from_secs(15));
    let restore_ok = restore_result.is_ok();

    // The invariant: the entity must survive in one of the two homes —
    // never NEITHER (the same-version prune must not consume a concurrent
    // re-trash).
    let live = nask_core::issue::find_issue_path(&vault, &issue.id).is_ok();
    let trashed = archive::read_trashed(&vault, &issue.id).unwrap().is_some();
    assert!(
        live || trashed,
        "restore racing a delete must never leave the entity in NEITHER the \
         live layout nor the trash log (the same-version prune must not \
         consume a concurrent re-trash): live={live} trashed={trashed} \
         restore_ok={restore_ok} del_ok={}",
        del_result.is_ok()
    );
    fs::remove_dir_all(&vault.root).ok();
}

// doctor archive-compaction hygiene: the trigger threshold and the
// pending-journal emitters compaction emits. The doctor itself is
// e2e-tested in nask-cli/tests/cli_test.rs; these cover the core seam.
// ---------------------------------------------------------------------------

#[test]
fn doctor_compact_threshold_defaults_and_config_override() {
    let vault = temp_vault("doctor-threshold");
    let config = ArchiveConfig::default();
    assert!(
        (archive::doctor_compact_threshold(&config) - archive::DEFAULT_DOCTOR_COMPACT_DIRTY_RATIO)
            .abs()
            < 1e-9
    );
    let configured = ArchiveConfig {
        compact_dirty_ratio: Some(0.3),
        ..ArchiveConfig::default()
    };
    assert!((archive::doctor_compact_threshold(&configured) - 0.3).abs() < 1e-9);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn compaction_emits_pending_journal_upserts_for_surviving_ids() {
    let vault = temp_vault("compact-journal-survivors");
    let issue = create_and_close(&vault, "Chop journal", "closed");
    let id = issue.id.clone();
    let s1 = archive::archive_line(&issue).unwrap();
    let d1 = delta_fn(
        &archive::DeltaAction::CommentAdd {
            body: "drop".to_string(),
            author: "a".to_string(),
            reply_to: None,
        },
        &id,
        "2026-08-05T01:00:00Z",
    );
    let mut resnapped = issue;
    resnapped.labels.push("post".to_string());
    let s2 = archive::archive_line(&resnapped).unwrap();
    let other = create_and_close(&vault, "Journal other", "closed");
    let s3 = archive::archive_line(&other).unwrap();
    write_archive_lines(&vault, "closed.jsonl", &[s1, d1, s2, s3]);

    let reports = compact_global_log(&vault);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].after_lines, 2, "{reports:?}");

    let journal_path = vault.root.join(".nask").join("index").join("pending.json");
    let text = fs::read_to_string(&journal_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    let entries = parsed["entries"].as_object().expect("entries object");
    let survivor_key = format!("issues/.archive/closed.jsonl#{id}");
    let other_key = format!("issues/.archive/closed.jsonl#{}", other.id);
    assert_eq!(
        entries
            .get(&survivor_key)
            .and_then(serde_json::Value::as_str),
        Some("upsert"),
        "surviving id must be journaled upsert: {text}"
    );
    assert_eq!(
        entries.get(&other_key).and_then(serde_json::Value::as_str),
        Some("upsert"),
        "other surviving id must be journaled upsert: {text}"
    );
    assert!(
        !text.contains("delete"),
        "no evictions -> no deletes: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn compaction_succeeds_when_the_pending_journal_is_unwritable() {
    let vault = temp_vault("compact-journal-failsafe");
    let issue = create_and_close(&vault, "Failsafe", "closed");
    // Two snapshots of the same id: the first is superseded, so compaction
    // is a real chop (to the last snapshot) — NOT a delta-only log, which
    // the chop retains by design.
    let mut resnapped = issue.clone();
    resnapped.labels.push("post".to_string());
    write_archive_lines(
        &vault,
        "closed.jsonl",
        &[
            archive::archive_line(&issue).unwrap(),
            archive::archive_line(&resnapped).unwrap(),
        ],
    );
    // Block the journal home: pending.json becomes a DIRECTORY, so both the
    // journal RMW read and the temp+rename journal write fail.
    fs::create_dir_all(vault.root.join(".nask").join("index").join("pending.json")).unwrap();

    let reports = compact_global_log(&vault);
    // The invariant: a journal failure NEVER fails the mutation.
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].after_lines, 1, "{reports:?}");
    assert_eq!(archive_text(&vault, "closed.jsonl").lines().count(), 1);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// operator archive verb: compact already-closed markdown files
// ---------------------------------------------------------------------------

/// A vault whose archive policy leaves closed issues as markdown files —
/// the state the operator verb exists for (`archive_statuses: []` keeps the
/// file on close).
fn closed_markdown_vault(name: &str) -> Vault {
    let vault = temp_vault(name);
    set_archive_config(&vault, "archive:\n  archive_statuses: []\n");
    vault
}

/// The live markdown path of `issue` under its status directory.
fn issue_file(vault: &Vault, issue: &nask_core::issue::Issue) -> std::path::PathBuf {
    vault
        .issues_dir()
        .join(issue.status.to_string())
        .join(format!("{}-{}.md", issue.id, issue.slug))
}

#[test]
fn archive_closed_issues_compacts_closed_files_and_leaves_open_issues() {
    let vault = closed_markdown_vault("verb-all");
    let closed = create_and_close(&vault, "Closed one", "done");
    let open = nask_core::issue::create_issue(&vault, "Open one", Some("body")).unwrap();
    assert!(issue_file(&vault, &closed).is_file());
    assert!(issue_file(&vault, &open).is_file());

    let report = archive::archive_closed_issues(&vault, &[], false).unwrap();
    assert_eq!(report.archived, vec![closed.id.clone()]);
    assert!(!report.dry_run);
    assert!(
        !issue_file(&vault, &closed).exists(),
        "closed markdown must be compacted away"
    );
    assert!(
        issue_file(&vault, &open).is_file(),
        "open markdown must be untouched"
    );

    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 1, "one record per compacted issue");
    let read_back = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Closed);
    assert_eq!(read_back.title, "Closed one");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_closed_issues_refuses_a_named_open_issue() {
    let vault = closed_markdown_vault("verb-open-refused");
    let open = nask_core::issue::create_issue(&vault, "Open one", Some("body")).unwrap();

    let error = archive::archive_closed_issues(&vault, std::slice::from_ref(&open.id), false)
        .expect_err("an open issue must be refused");
    let message = error.to_string();
    assert!(message.contains("refusing"), "{message}");
    assert!(message.contains(&open.id), "{message}");
    assert!(message.contains("open"), "{message}");

    // Nothing was touched: the file is live and no archive log was created.
    assert!(issue_file(&vault, &open).is_file());
    assert!(!archive_path(&vault, "closed.jsonl").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_closed_issues_named_batch_refuses_before_writing_any() {
    // The named-id classification is fail-fast: a later open id refuses
    // the whole request before an earlier closed id is compacted.
    let vault = closed_markdown_vault("verb-batch-refused");
    let closed = create_and_close(&vault, "Closed first", "done");
    let open = nask_core::issue::create_issue(&vault, "Open second", Some("body")).unwrap();

    let error = archive::archive_closed_issues(&vault, &[closed.id.clone(), open.id], false)
        .expect_err("the batch must be refused");
    assert!(error.to_string().contains("refusing"), "{error}");
    assert!(
        issue_file(&vault, &closed).is_file(),
        "the closed id must not be compacted when a later id refuses"
    );
    assert!(!archive_path(&vault, "closed.jsonl").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_closed_issues_dry_run_lists_without_writing() {
    let vault = closed_markdown_vault("verb-dry-run");
    let closed = create_and_close(&vault, "Closed one", "done");
    let second = create_and_close(&vault, "Closed two", "done");

    let report = archive::archive_closed_issues(&vault, &[], true).unwrap();
    assert!(report.dry_run);
    let mut expected = vec![closed.id.clone(), second.id.clone()];
    expected.sort();
    assert_eq!(report.archived, expected);
    assert!(
        issue_file(&vault, &closed).is_file(),
        "dry run writes nothing"
    );
    assert!(issue_file(&vault, &second).is_file());
    assert!(!archive_path(&vault, "closed.jsonl").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_closed_issues_is_idempotent_and_reports_already_archived() {
    let vault = closed_markdown_vault("verb-idempotent");
    let closed = create_and_close(&vault, "Closed one", "done");

    let first = archive::archive_closed_issues(&vault, &[], false).unwrap();
    assert_eq!(first.archived, vec![closed.id.clone()]);
    let lines = archive_text(&vault, "closed.jsonl").lines().count();

    // A re-run finds no live closed files: no-op, no new records.
    let second = archive::archive_closed_issues(&vault, &[], false).unwrap();
    assert!(second.archived.is_empty(), "{second:?}");
    assert_eq!(
        lines,
        archive_text(&vault, "closed.jsonl").lines().count(),
        "a re-run must not append records"
    );

    // Naming the already-archived id is an idempotent no-op that reports it.
    let named =
        archive::archive_closed_issues(&vault, std::slice::from_ref(&closed.id), false).unwrap();
    assert_eq!(named.already_archived, vec![closed.id]);
    assert_eq!(named.archived, [] as [std::string::String; 0]);
    assert_eq!(lines, archive_text(&vault, "closed.jsonl").lines().count());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_issue_round_trips_back_to_live_markdown() {
    // The operator compaction writes the same record shape as the internal
    // close seam, so the existing reopen path materializes it back: the
    // round-trip is close -> archive -> reopen -> live.
    let vault = closed_markdown_vault("verb-round-trip");
    let closed = create_and_close(&vault, "Round trip", "done");
    archive::archive_closed_issues(&vault, &[], false).unwrap();
    assert!(!issue_file(&vault, &closed).exists());
    assert!(
        archive::read_closed_archived(&vault, &closed.id)
            .unwrap()
            .is_some(),
        "the compacted record must resolve through the archive read paths"
    );

    let mut archived = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(archived.status, IssueStatus::Closed);
    archived.reopen("2026-09-14T00:00:00Z").unwrap();
    nask_core::issue::write_issue(&vault, &archived).unwrap();

    let live = issue_file(&vault, &archived);
    assert!(live.is_file(), "reopen must materialize the markdown file");
    let read_back = nask_core::issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(read_back.status, IssueStatus::Open);
    assert_eq!(read_back.title, "Round trip");
    assert!(
        read_back
            .history
            .iter()
            .any(|entry| entry.contains("closed -> open")),
        "round-trip history must survive: {:?}",
        read_back.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_archive_runs_compact_each_issue_exactly_once() {
    // Two processes run the verb over the same vault: the per-issue flock
    // serializes the read-verify-compact cycle, so each issue compacts
    // exactly once and no duplicate records appear.
    let vault = closed_markdown_vault("verb-concurrent");
    let first = create_and_close(&vault, "First", "done");
    let second = create_and_close(&vault, "Second", "done");
    let root = vault.root.clone();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<JoinHandle<nask_core::archive::ArchiveClosedReport>> = (0..2)
        .map(|_| {
            let root = root.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let vault = Vault::discover(&root).expect("discover vault");
                barrier.wait();
                archive::archive_closed_issues(&vault, &[], false).expect("archive run")
            })
        })
        .collect();
    let reports: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("archive thread"))
        .collect();
    let total: usize = reports.iter().map(|report| report.archived.len()).sum();
    assert_eq!(
        total, 2,
        "each issue must compact exactly once across both runs: {reports:?}"
    );
    let text = archive_text(&vault, "closed.jsonl");
    assert_eq!(text.lines().count(), 2, "no duplicate records: {text}");
    for id in [&first.id, &second.id] {
        assert!(
            archive::read_closed_archived(&vault, id).unwrap().is_some(),
            "{id} must resolve"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// operator hydrate: materialize the effective fold from the parsed record —
// slug, comments, history, linked commits, and passthrough fields intact;
// collision-refusing; the record stays untouched (shadowed, not removed)
// ---------------------------------------------------------------------------

/// An archived issue carrying the full fidelity surface: a title-derived
/// slug, linked commits, a hand-added passthrough field, and a post-close
/// comment delta the fold must replay.
fn archived_fidelity_issue(vault: &Vault) -> nask_core::issue::Issue {
    let mut issue = nask_core::issue::create_issue(
        vault,
        "Hydrate fidelity probe",
        Some("Body text for hydrate."),
    )
    .unwrap();
    issue.extra.insert(
        serde_yaml::Value::String("custom_field".to_string()),
        serde_yaml::Value::String("custom value".to_string()),
    );
    issue.linked_commits = Some(vec![nask_core::git_links::LinkedCommit {
        sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
        subject: "feat: linked commit".to_string(),
        date: "2026-09-01T09:00:00Z".to_string(),
    }]);
    issue.close("done", "2026-09-01T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(vault, &issue).unwrap();
    archive::archive_comment_add(
        vault,
        &issue.id,
        "post-close comment",
        "tester",
        "2026-09-02T10:00:00Z",
        None,
    )
    .unwrap();
    issue
}

#[test]
fn hydrate_materializes_the_fold_with_slug_comments_history_and_passthrough() {
    let vault = temp_vault("hydrate-fidelity");
    let issue = archived_fidelity_issue(&vault);
    let log_before = archive_text(&vault, "closed.jsonl");

    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();
    assert_eq!(report.hydrated.len(), 1, "one id hydrated");
    assert_eq!(report.already_live, [] as [std::string::String; 0]);
    assert!(!report.dry_run);
    let row = &report.hydrated[0];

    // Slug fidelity: the file lands at <id>-<slug>.md (the unified-edit
    // hydration path drops the slug; the operator verb must not).
    let expected = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert_eq!(row.path, expected);
    assert!(expected.is_file(), "hydrate must write the markdown file");

    let text = fs::read_to_string(&expected).unwrap();
    let parsed = nask_core::issue::parse_issue(&expected.display().to_string(), &text).unwrap();
    assert_eq!(parsed.id, issue.id);
    assert_eq!(
        parsed.slug, issue.slug,
        "the slug survives via the filename"
    );
    assert_eq!(parsed.status, IssueStatus::Closed);
    assert_eq!(parsed.title, "Hydrate fidelity probe");
    assert_eq!(parsed.body, "Body text for hydrate.");
    // The post-close comment delta folded into the materialized file.
    assert_eq!(parsed.comments.len(), 1);
    assert_eq!(parsed.comments[0].body, "post-close comment");
    // History survives (close + the folded comment entry).
    assert!(
        parsed.history.iter().any(|h| h.contains("closed: done")),
        "{:?}",
        parsed.history
    );
    assert!(
        parsed.history.iter().any(|h| h.contains("comment added")),
        "{:?}",
        parsed.history
    );
    // Linked commits and passthrough fields survive verbatim.
    let commits = parsed.linked_commits.expect("linked commits survive");
    assert_eq!(commits[0].sha, "0123456789abcdef0123456789abcdef01234567");
    assert_eq!(
        parsed.extra[&serde_yaml::Value::String("custom_field".into())],
        serde_yaml::Value::String("custom value".into())
    );
    // The read-back token is the live file's raw-bytes token (what the
    // unified read emits and the edit seam binds).
    assert_eq!(row.version, nask_core::edit_batch::version_for(&text));
    // The record is untouched (byte-identical log) and shadowed on read.
    assert_eq!(archive_text(&vault, "closed.jsonl"), log_before);
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(read_back.comments.len(), 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_refuses_a_live_file_and_names_the_path() {
    let vault = temp_vault("hydrate-collision");
    let issue = create_and_close(&vault, "Collision", "done");
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();
    let live = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    let before = fs::read_to_string(&live).unwrap();

    let error = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .expect_err("a live file must refuse the hydrate");
    let message = error.to_string();
    assert!(
        message.contains(&nask_core::graph::vault_relative_path(&vault, &live)),
        "the refusal names the live path: {message}"
    );
    assert_eq!(
        fs::read_to_string(&live).unwrap(),
        before,
        "the refused hydrate leaves the live file untouched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_classifies_the_whole_batch_before_writing() {
    let vault = temp_vault("hydrate-batch");
    let first = create_and_close(&vault, "First", "done");
    let second = create_and_close(&vault, "Second", "done");
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&second.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();

    let ids = [first.id.clone(), second.id];
    let error = archive::hydrate_issues(&vault, &ids, &HydrateOptions::default(), false)
        .expect_err("the collision refuses the whole batch");
    assert!(
        matches!(error, archive::ArchiveError::LiveFileExists { .. }),
        "{error:?}"
    );
    // The first id was NOT written: classification precedes any write.
    assert!(
        !vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", first.id, first.slug))
            .exists(),
        "no partial write before the batch is accepted"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_force_overwrites_the_live_file_from_the_record() {
    let vault = temp_vault("hydrate-force");
    let issue = archived_fidelity_issue(&vault);
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();
    let live = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    fs::write(&live, "hand-broken bytes").unwrap();

    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions {
            force: true,
            if_missing: false,
        },
        false,
    )
    .unwrap();
    assert_eq!(report.hydrated.len(), 1);
    let parsed = nask_core::issue::parse_issue(
        &live.display().to_string(),
        &fs::read_to_string(&live).unwrap(),
    )
    .unwrap();
    assert_eq!(
        parsed.comments.len(),
        1,
        "the record's fold overwrote the file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_if_missing_skips_live_ids_as_noops() {
    let vault = temp_vault("hydrate-if-missing");
    let issue = create_and_close(&vault, "Skip me", "done");
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();
    let live = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    let before = fs::read_to_string(&live).unwrap();

    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions {
            force: false,
            if_missing: true,
        },
        false,
    )
    .unwrap();
    assert_eq!(
        report.hydrated,
        [] as [nask_core::archive::HydratedIssue; 0]
    );
    assert_eq!(
        report.already_live.as_slice(),
        std::slice::from_ref(&issue.id)
    );
    assert_eq!(fs::read_to_string(&live).unwrap(), before, "no-op bytes");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_obeys_hydrate_statuses_with_force_override() {
    let vault = temp_vault("hydrate-policy");
    let issue = create_and_close(&vault, "Policy", "done");
    set_archive_config(&vault, "archive:\n  hydrate_statuses: [open]\n");

    let error = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .expect_err("a denied status must refuse");
    assert!(
        error.to_string().contains("archive.hydrate_statuses"),
        "{error}"
    );

    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions {
            force: true,
            if_missing: false,
        },
        false,
    )
    .unwrap();
    assert_eq!(report.hydrated.len(), 1, "force overrides the policy gate");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_dry_run_plans_without_writing() {
    let vault = temp_vault("hydrate-dry");
    let issue = create_and_close(&vault, "Dry", "done");
    let log_before = archive_text(&vault, "closed.jsonl");

    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        true,
    )
    .unwrap();
    assert!(report.dry_run);
    assert_eq!(report.hydrated.len(), 1, "the plan lists the id");
    assert!(
        !report.hydrated[0].path.exists(),
        "a dry run writes nothing: {:?}",
        report.hydrated[0].path
    );
    assert_eq!(archive_text(&vault, "closed.jsonl"), log_before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_refuses_a_trashed_id() {
    let vault = temp_vault("hydrate-trashed");
    let issue = nask_core::issue::create_issue(&vault, "Trash me", Some("body")).unwrap();
    nask_core::issue::delete_issue_checked(&vault, &issue.id, &issue.version()).unwrap();

    let error = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .expect_err("deletion is terminal — restore is the reversal");
    assert!(
        matches!(error, archive::ArchiveError::Trashed(_)),
        "{error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hydrate_unknown_id_is_not_found() {
    let vault = temp_vault("hydrate-unknown");
    let error = archive::hydrate_issues(
        &vault,
        &["NASK-nope00".to_string()],
        &HydrateOptions::default(),
        false,
    )
    .expect_err("no archived record");
    assert!(
        matches!(error, archive::ArchiveError::NotFound(_)),
        "{error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_hydrates_serialize_and_the_second_sees_the_live_file() {
    // The per-issue lock spans the collision check and the markdown write,
    // so two hydrates of the same id serialize: exactly one writes, the
    // other refuses on the observed live file.
    let vault = temp_vault("hydrate-race");
    let issue = create_and_close(&vault, "Race", "done");
    let root = vault.root.clone();
    let id = issue.id.clone();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<JoinHandle<Result<archive::HydrateReport, archive::ArchiveError>>> = (0..2)
        .map(|_| {
            let root = root.clone();
            let barrier = Arc::clone(&barrier);
            let id = id.clone();
            std::thread::spawn(move || {
                let vault = Vault::discover(&root).expect("discover vault");
                barrier.wait();
                archive::hydrate_issues(
                    &vault,
                    std::slice::from_ref(&id),
                    &HydrateOptions::default(),
                    false,
                )
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("hydrate thread"))
        .collect();
    let ok = results.iter().filter(|result| result.is_ok()).count();
    let refused = results
        .iter()
        .filter(|result| matches!(result, Err(archive::ArchiveError::LiveFileExists { .. })))
        .count();
    assert_eq!((ok, refused), (1, 1), "{results:?}");
    let live = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(live.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// read-only operator surfaces: list / inspect / verify
// ---------------------------------------------------------------------------

#[test]
fn archive_list_reports_effective_records_with_fold_counts_and_shadowing() {
    let vault = temp_vault("list-rows");
    let first = archived_fidelity_issue(&vault); // 1 snapshot + 1 comment delta
    let second = create_and_close(&vault, "Second archived", "done");
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&second.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();

    let rows = archive::list_archive_records(&vault, &ArchiveListFilter::default()).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let row = rows.iter().find(|row| row.id == first.id).unwrap();
    assert_eq!(row.snapshots, 1);
    assert_eq!(row.deltas, 1, "the folded comment delta is counted");
    assert!(!row.shadowed);
    assert_eq!(row.status, IssueStatus::Closed);
    assert_eq!(row.title, "Hydrate fidelity probe");
    let row = rows.iter().find(|row| row.id == second.id).unwrap();
    assert!(
        row.shadowed,
        "a hydrated record is shadowed by its live file"
    );
    assert_eq!(row.updated_at, "2026-08-04T10:00:00Z");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_list_filters_by_id_status_project_and_window() {
    let vault = temp_vault("list-filter");
    let recent = archived_fidelity_issue(&vault); // effective updated_at 2026-09-02
    let old = create_and_close(&vault, "Older archived", "done"); // updated_at 2026-08-04

    let by_id = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            id: Some(old.id.clone()),
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].id, old.id);

    let by_status = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            status: Some(IssueStatus::Open),
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert!(by_status.is_empty(), "no record carries an open status");

    let by_project = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            project: Some("somewhere".to_string()),
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert!(by_project.is_empty(), "projectless records do not match");

    let since = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            since: Some("2026-09-01".to_string()),
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert_eq!(since.len(), 1);
    assert_eq!(since[0].id, recent.id);

    let until = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            until: Some("2026-08-31".to_string()),
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert_eq!(until.len(), 1);
    assert_eq!(until[0].id, old.id);

    let error = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            since: Some("not-a-date".to_string()),
            ..ArchiveListFilter::default()
        },
    )
    .expect_err("a malformed window bound is a loud usage error");
    assert!(
        matches!(error, archive::ArchiveError::Usage(_)),
        "{error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_log_stats_reports_lines_ids_folds_dirty_ratio_and_shadowing() {
    let vault = temp_vault("list-summary");
    let issue = archived_fidelity_issue(&vault); // 1 snapshot + 1 delta
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();

    let stats = archive::archive_log_stats(&vault, false).unwrap();
    assert_eq!(stats.len(), 1, "one global closed log");
    let log = &stats[0];
    assert_eq!(log.lines, 2);
    assert_eq!(log.ids, 1);
    assert_eq!(log.v2_snapshots, 0);
    assert_eq!(log.snapshots, 1);
    assert_eq!(log.deltas, 1);
    assert_eq!(log.invalid, 0);
    assert_eq!(log.shadowed, 1);
    assert!((log.dirty_ratio - 0.5).abs() < 1e-9, "{}", log.dirty_ratio);
    assert!(log.bytes > 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_inspect_reports_every_line_digest_and_shadow_state() {
    let vault = temp_vault("inspect");
    let issue = archived_fidelity_issue(&vault);

    let report = archive::inspect_archived(&vault, &issue.id)
        .unwrap()
        .expect("the archived id resolves");
    assert_eq!(report.id, issue.id);
    assert_eq!(report.lines.len(), 2, "{:?}", report.lines);
    let snapshot = &report.lines[0];
    assert_eq!(snapshot.kind, ArchiveLineKind::Snapshot);
    assert_eq!(snapshot.line, 1);
    assert_eq!(snapshot.hash_ok, Some(true));
    assert_eq!(snapshot.at, None);
    let delta = &report.lines[1];
    assert_eq!(delta.kind, ArchiveLineKind::Delta);
    assert_eq!(delta.line, 2);
    assert_eq!(delta.at.as_deref(), Some("2026-09-02T10:00:00Z"));
    assert_eq!(delta.action.as_deref(), Some("comment_add"));
    assert_eq!(delta.hash_ok, Some(true));
    assert_eq!(report.effective.comments.len(), 1);
    assert_eq!(
        report.digest,
        archive::content_hash(&archive::canonical_snapshot_line(&report.effective)),
        "the effective digest is the canonical record projection"
    );
    assert!(!report.shadowed);
    assert!(report.live_path.is_none());
    assert_eq!(report.linked_commits.len(), 1);

    // After hydration the record is shadowed and the live path is named.
    archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &HydrateOptions::default(),
        false,
    )
    .unwrap();
    let shadowed = archive::inspect_archived(&vault, &issue.id)
        .unwrap()
        .unwrap();
    assert!(shadowed.shadowed);
    assert_eq!(
        shadowed.live_path.unwrap(),
        vault
            .issues_dir()
            .join("closed")
            .join(format!("{}-{}.md", issue.id, issue.slug))
    );

    assert!(
        archive::inspect_archived(&vault, "NASK-nope00")
            .unwrap()
            .is_none(),
        "an unknown id is a clean negative"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_verify_is_clean_on_tool_written_logs() {
    let vault = temp_vault("verify-clean");
    let _first = archived_fidelity_issue(&vault);
    let _second = create_and_close(&vault, "Second verified", "done");

    let report = archive::verify_archives(&vault, None).unwrap();
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.logs.len(), 1, "no trash log exists yet");
    assert_eq!(report.logs[0].lines, 3);
    assert_eq!(report.logs[0].ids, 2);
    assert_eq!(report.duplicate_ids, [] as [std::string::String; 0]);
    assert_eq!(report.cross_log_ids, [] as [std::string::String; 0]);

    // A single-log scope verifies the named log only.
    let path = archive_path(&vault, "closed.jsonl");
    let scoped = archive::verify_archives(&vault, Some(&path)).unwrap();
    assert_eq!(scoped.logs.len(), 1);
    assert_eq!(
        scoped.findings,
        [] as [nask_core::archive::ArchiveVerifyFinding; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_verify_flags_hash_mismatch_parse_badkind_and_orphan_delta() {
    let vault = temp_vault("verify-corrupt");
    let issue = create_and_close(&vault, "Corrupt me", "done");
    let path = archive_path(&vault, "closed.jsonl");
    let mut log = fs::read_to_string(&path).unwrap();
    log = log.replacen(
        "\"content_hash\":\"sha256:",
        "\"content_hash\":\"sha256:0000",
        1,
    );
    log.push_str("{not json\n");
    log.push_str("{\"kind\":\"bogus\"}\n");
    log.push_str(
        "{\"kind\":\"delta\",\"id\":\"NASK-orphan\",\"at\":\"2026-09-03T00:00:00Z\",\
         \"action\":\"history_append\",\"text\":\"orphan\"}\n",
    );
    fs::write(&path, log).unwrap();

    let report = archive::verify_archives(&vault, None).unwrap();
    assert!(
        report.findings.iter().any(|finding| {
            finding.kind == ArchiveVerifyFindingKind::HashMismatch
                && finding.id.as_deref() == Some(issue.id.as_str())
        }),
        "hash mismatch: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == ArchiveVerifyFindingKind::InvalidRecord),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == ArchiveVerifyFindingKind::BadKind),
        "{:?}",
        report.findings
    );
    assert!(
        report.findings.iter().any(|finding| {
            finding.kind == ArchiveVerifyFindingKind::OrphanDelta
                && finding.id.as_deref() == Some("NASK-orphan")
        }),
        "{:?}",
        report.findings
    );
    // The stats walk stays lenient: corruption is counted, never fatal.
    assert_eq!(report.logs[0].invalid, 2, "the two unparseable lines");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_verify_reports_duplicate_chains_and_cross_log_overlap() {
    let vault = temp_vault("verify-dupes");
    let issue = create_and_close(&vault, "Reclose", "done");
    let mut archived = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    archived.reopen("2026-08-05T00:00:00Z").unwrap();
    nask_core::issue::write_issue(&vault, &archived).unwrap();
    archived
        .close("again", "2026-08-06T00:00:00Z", false)
        .unwrap();
    nask_core::issue::write_issue(&vault, &archived).unwrap();
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();
    nask_core::issue::delete_issue_checked(&vault, &issue.id, &token).unwrap();

    let report = archive::verify_archives(&vault, None).unwrap();
    assert_eq!(
        report.duplicate_ids.as_slice(),
        std::slice::from_ref(&issue.id),
        "two snapshots for the id until compaction"
    );
    assert_eq!(
        report.cross_log_ids.as_slice(),
        std::slice::from_ref(&issue.id),
        "the closed and trash logs both carry the id"
    );
    assert!(
        report.findings.is_empty(),
        "duplicate chains and overlaps are informational: {:?}",
        report.findings
    );
    assert_eq!(report.logs.len(), 2, "closed + trash");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Segment layout (S1): the archive is a LOG SET — the current
// `closed.jsonl` plus sealed `closed-<YYYYMM>-<NNN>.jsonl` segments.
// The total order is segments by (YYYYMM, NNN) ascending, then the current
// file; line order within a file. Never timestamps.
// ---------------------------------------------------------------------------

/// Write one archive file (current or sealed segment) by exact name,
/// creating the archive directory when the fixture has no current log.
fn write_log(vault: &Vault, file: &str, lines: &[String]) {
    let path = archive_path(vault, file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(path, text).unwrap();
}

/// Close an issue and MOVE its snapshot line out of the current log into
/// `file` — the hand-built layout a rotation leaves behind.
fn close_into_segment(vault: &Vault, file: &str, title: &str) -> nask_core::issue::Issue {
    let issue = create_and_close(vault, title, "done");
    let line = archive::archive_line(&issue).unwrap();
    write_log(vault, file, &[line]);
    fs::remove_file(archive_path(vault, "closed.jsonl")).unwrap();
    issue
}

#[test]
fn read_folds_a_chain_split_across_segments() {
    let vault = temp_vault("segments-fold");
    let issue = close_into_segment(&vault, "closed-2026-10-001.jsonl", "Split chain");
    let id = issue.id;

    let comment = archive::delta_line(
        &id,
        "2026-09-02T10:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "segment comment".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    write_log(&vault, "closed-2026-11-001.jsonl", &[comment]);

    let history = archive::delta_line(
        &id,
        "2026-09-03T10:00:00Z",
        &archive::DeltaAction::HistoryAppend {
            text: "note: current file".to_string(),
        },
    )
    .unwrap();
    write_log(&vault, "closed.jsonl", &[history]);

    let folded = archive::read_archived(&vault, &id)
        .unwrap()
        .expect("the chain folds across segments");
    assert!(
        folded.comments.iter().any(|c| c.body == "segment comment"),
        "the segment delta folds onto the earlier segment's snapshot: {:?}",
        folded.comments
    );
    assert!(
        folded
            .history
            .iter()
            .any(|h| h.ends_with("note: current file")),
        "the current file's delta folds last: {:?}",
        folded.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_prefers_the_later_segment_snapshot() {
    let vault = temp_vault("segments-later-snapshot");
    let first = create_and_close(&vault, "First state", "done");
    let id = first.id.clone();
    write_log(
        &vault,
        "closed-2026-10-001.jsonl",
        &[archive::archive_line(&first).unwrap()],
    );

    let mut second = first.clone();
    second.title = "Second state".to_string();
    write_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[archive::archive_line(&second).unwrap()],
    );

    let mut third = first;
    third.title = "Third state".to_string();
    write_log(
        &vault,
        "closed.jsonl",
        &[archive::archive_line(&third).unwrap()],
    );

    let folded = archive::read_archived(&vault, &id).unwrap().unwrap();
    assert_eq!(folded.title, "Third state", "the current file folds last");

    fs::remove_file(archive_path(&vault, "closed.jsonl")).unwrap();
    let folded = archive::read_archived(&vault, &id).unwrap().unwrap();
    assert_eq!(
        folded.title, "Second state",
        "the later segment wins over the earlier one"
    );

    fs::remove_file(archive_path(&vault, "closed-2026-11-001.jsonl")).unwrap();
    let folded = archive::read_archived(&vault, &id).unwrap().unwrap();
    assert_eq!(folded.title, "First state", "the earliest segment remains");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn closed_effective_records_is_log_deterministic() {
    let vault = temp_vault("segments-effective");
    let older = create_and_close(&vault, "Older record", "done");
    let newer = create_and_close(&vault, "Newer record", "done");
    write_log(
        &vault,
        "closed-2026-10-001.jsonl",
        &[archive::archive_line(&older).unwrap()],
    );
    write_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[archive::archive_line(&newer).unwrap()],
    );

    let mut superseded = older.clone();
    superseded.title = "Older record, re-snapshotted".to_string();
    write_log(
        &vault,
        "closed.jsonl",
        &[archive::archive_line(&superseded).unwrap()],
    );

    let first = archive::closed_effective_records(&vault).unwrap();
    let second = archive::closed_effective_records(&vault).unwrap();
    assert_eq!(first, second, "the fold is deterministic");
    assert_eq!(first.len(), 2, "one effective record per id: {first:?}");
    let older = first.iter().find(|r| r.id == older.id).unwrap();
    assert_eq!(
        older.title, "Older record, re-snapshotted",
        "the current file's re-snapshot wins across the set"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn inspect_lists_lines_across_segments_in_order() {
    let vault = temp_vault("segments-inspect");
    let issue = close_into_segment(
        &vault,
        "closed-2026-10-001.jsonl",
        "Inspect across segments",
    );
    let id = issue.id.clone();

    let comment = archive::delta_line(
        &id,
        "2026-09-02T10:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "inspect comment".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    write_log(&vault, "closed-2026-11-001.jsonl", &[comment]);

    let mut resnapshot = issue;
    resnapshot.title = "Inspect across segments, re-snapshotted".to_string();
    write_log(
        &vault,
        "closed.jsonl",
        &[archive::archive_line(&resnapshot).unwrap()],
    );

    let report = archive::inspect_archived(&vault, &id)
        .unwrap()
        .expect("the archived id resolves across segments");
    assert_eq!(report.lines.len(), 3, "{:?}", report.lines);
    assert!(
        report.lines[0].log.ends_with("closed-2026-10-001.jsonl"),
        "{:?}",
        report.lines
    );
    assert!(
        report.lines[1].log.ends_with("closed-2026-11-001.jsonl"),
        "{:?}",
        report.lines
    );
    assert!(
        report.lines[2].log.ends_with("closed.jsonl"),
        "{:?}",
        report.lines
    );
    assert_eq!(report.lines[2].kind, ArchiveLineKind::Snapshot);
    assert_eq!(
        report.effective.title, "Inspect across segments, re-snapshotted",
        "the effective record is the last one in total order"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn list_reports_the_effective_segment_and_aggregates_counts() {
    let vault = temp_vault("segments-list");
    let issue = close_into_segment(&vault, "closed-2026-10-001.jsonl", "Listed record");
    let id = issue.id;

    let comment = archive::delta_line(
        &id,
        "2026-09-02T10:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "list comment".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    write_log(&vault, "closed-2026-11-001.jsonl", &[comment]);

    let rows = archive::list_archive_records(&vault, &ArchiveListFilter::default()).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.id, id);
    assert!(
        row.log.ends_with("closed-2026-11-001.jsonl"),
        "the row names the file carrying the id's last line: {}",
        row.log
    );
    assert_eq!(row.snapshots, 1);
    assert_eq!(row.deltas, 1, "the segment delta is counted");
    assert_eq!(row.updated_at, "2026-09-02T10:00:00Z");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn mutation_appends_to_the_current_file_when_the_record_lives_in_a_segment() {
    let vault = temp_vault("segments-mutation");
    let issue = close_into_segment(&vault, "closed-2026-10-001.jsonl", "Segment-only record");
    let id = issue.id;
    let segment_before = fs::read(archive_path(&vault, "closed-2026-10-001.jsonl")).unwrap();
    assert!(
        !archive_path(&vault, "closed.jsonl").exists(),
        "the fixture has no current file"
    );

    archive::archive_comment_add(
        &vault,
        &id,
        "post-close comment",
        "tester",
        "2026-09-02T10:00:00Z",
        None,
    )
    .unwrap();

    let segment_after = fs::read(archive_path(&vault, "closed-2026-10-001.jsonl")).unwrap();
    assert_eq!(
        segment_before, segment_after,
        "a sealed segment is never mutated"
    );
    let current = archive_text(&vault, "closed.jsonl");
    assert_eq!(current.lines().count(), 1, "{current}");
    assert!(
        current.contains(r#""kind":"delta""#),
        "closed logs take the delta form: {current}"
    );
    assert!(current.contains(&id), "{current}");

    let folded = archive::read_archived(&vault, &id).unwrap().unwrap();
    assert!(
        folded
            .comments
            .iter()
            .any(|c| c.body == "post-close comment"),
        "the mutation folds over the segment's snapshot: {:?}",
        folded.comments
    );

    // One lock key per logical log: the canonical current path, not the
    // segment the record was read from.
    let lock = vault.root.join(".nask").join("locks").join(format!(
        "{}.lock",
        nask_core::edit_batch::version_for(&format!(
            "path:{}",
            archive::closed_archive_path(&vault).display()
        ))
    ));
    assert!(
        lock.is_file(),
        "the append locks the logical log's current path: {lock:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn verify_reports_one_row_per_segment_and_folds_orphans_across_them() {
    let vault = temp_vault("segments-verify");
    let issue = close_into_segment(
        &vault,
        "closed-2026-10-001.jsonl",
        "Verified across segments",
    );
    let id = issue.id;

    let comment = archive::delta_line(
        &id,
        "2026-09-02T10:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "verify comment".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    write_log(&vault, "closed-2026-11-001.jsonl", &[comment]);
    let other = create_and_close(&vault, "Current-only record", "done");

    let report = archive::verify_archives(&vault, None).unwrap();
    assert_eq!(
        report.logs.len(),
        3,
        "one row per segment plus the current file: {:?}",
        report.logs
    );
    assert!(
        report.findings.is_empty(),
        "the delta precedes no snapshot in TOTAL order: {:?}",
        report.findings
    );
    assert_eq!(report.duplicate_ids.len(), 0, "{:?}", report.duplicate_ids);

    let findings = archive::archive_findings(&vault).unwrap();
    assert!(
        findings.is_empty(),
        "doctor folds orphan detection across segments: {findings:?}"
    );
    assert_ne!(other.id, id);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn reads_leave_archive_bytes_untouched() {
    let vault = temp_vault("segments-readonly");
    let first = close_into_segment(&vault, "closed-2026-10-001.jsonl", "Untouched one");
    let second = close_into_segment(&vault, "closed-2026-01-001.jsonl", "Untouched two");
    let comment = archive::delta_line(
        &first.id,
        "2026-09-02T10:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "read-only comment".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    write_log(&vault, "closed-2026-11-001.jsonl", &[comment]);
    write_log(
        &vault,
        "closed.jsonl",
        &[archive::archive_line(&second).unwrap()],
    );

    let names = [
        "closed-2026-01-001.jsonl",
        "closed-2026-10-001.jsonl",
        "closed-2026-11-001.jsonl",
        "closed.jsonl",
    ];
    let before: Vec<(Vec<u8>, std::time::SystemTime)> = names
        .iter()
        .map(|name| {
            let path = archive_path(&vault, name);
            (
                fs::read(&path).unwrap(),
                fs::metadata(&path).unwrap().modified().unwrap(),
            )
        })
        .collect();

    let _ = archive::read_archived(&vault, &first.id).unwrap().unwrap();
    let _ = archive::inspect_archived(&vault, &first.id)
        .unwrap()
        .unwrap();
    let _ = archive::list_archive_records(&vault, &ArchiveListFilter::default()).unwrap();
    let _ = archive::closed_effective_records(&vault).unwrap();
    let _ = archive::archive_log_stats(&vault, true).unwrap();
    let _ = archive::verify_archives(&vault, None).unwrap();
    let _ = archive::archive_findings(&vault).unwrap();

    let after: Vec<(Vec<u8>, std::time::SystemTime)> = names
        .iter()
        .map(|name| {
            let path = archive_path(&vault, name);
            (
                fs::read(&path).unwrap(),
                fs::metadata(&path).unwrap().modified().unwrap(),
            )
        })
        .collect();
    for (index, name) in names.iter().enumerate() {
        assert_eq!(
            before[index].0, after[index].0,
            "{name}: a read pass must not rewrite archive bytes"
        );
        assert_eq!(
            before[index].1, after[index].1,
            "{name}: a read pass must not touch the archive file"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn segments_order_by_period_then_ordinal() {
    let vault = temp_vault("segments-order");
    let issue = create_and_close(&vault, "Order base", "done");
    let line = archive::archive_line(&issue).unwrap();
    // Written in an order that is NOT the fold order.
    for name in [
        "closed-2026-11-002.jsonl",
        "closed-2026-10-010.jsonl",
        "closed-2026-11-001.jsonl",
    ] {
        write_log(&vault, name, std::slice::from_ref(&line));
    }

    let logs = archive::all_closed_logs(&vault);
    assert_eq!(logs.len(), 1, "one global closed log");
    let names = |paths: &[std::path::PathBuf]| -> Vec<String> {
        paths
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(
        names(logs[0].segments()),
        vec![
            "closed-2026-10-010.jsonl",
            "closed-2026-11-001.jsonl",
            "closed-2026-11-002.jsonl",
        ],
        "segments sort by (period, ordinal), never by timestamps"
    );
    assert_eq!(
        names(&logs[0].paths()),
        vec![
            "closed-2026-10-010.jsonl",
            "closed-2026-11-001.jsonl",
            "closed-2026-11-002.jsonl",
            "closed.jsonl",
        ],
        "the current file is last in the total order"
    );
    assert_eq!(
        names(&archive::all_closed_archive_paths(&vault)),
        names(&logs[0].paths()),
        "the flattened discovery view keeps the same order"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn segment_name_glob_order_matches_fold_order() {
    // The `-` separator is load-bearing: `-` (0x2D) sorts before `.`
    // (0x2E), so a plain `closed*.jsonl` glob is already in fold order.
    // An `_` separator (0x5F) would sort after `.` and silently invert it.
    let segment = "closed-2026-11-001.jsonl";
    let current = "closed.jsonl";
    let index = 6;
    assert_eq!(segment.as_bytes()[index], b'-');
    assert_eq!(current.as_bytes()[index], b'.');
    assert!(
        segment.as_bytes()[index] < current.as_bytes()[index],
        "the separator must sort before the current log's '.' so a closed*.jsonl glob is in fold order"
    );

    let vault = temp_vault("segments-glob-order");
    let issue = create_and_close(&vault, "Glob base", "done");
    let line = archive::archive_line(&issue).unwrap();
    for name in [
        "closed-2026-12-001.jsonl",
        "closed-2026-09-002.jsonl",
        "closed-2026-09-001.jsonl",
    ] {
        write_log(&vault, name, std::slice::from_ref(&line));
    }

    let dir = vault.issues_dir().join(".archive");
    let mut glob: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with("closed")
                && std::path::Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
        })
        .collect();
    glob.sort();
    let fold: Vec<String> = archive::all_closed_logs(&vault)[0]
        .paths()
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        glob, fold,
        "lexicographic glob order IS the fold order for well-formed names"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unexpected_archive_file_is_not_read_and_is_reported() {
    let vault = temp_vault("segments-unexpected");
    let known = create_and_close(&vault, "Known record", "done");
    let stray = create_and_close(&vault, "Stray record", "done");
    write_log(
        &vault,
        "closed.jsonl",
        &[archive::archive_line(&known).unwrap()],
    );
    // A typo'd segment name and the rejected monthly-only shape: neither
    // matches `closed-<YYYY>-<MM>-<NNN>.jsonl`, so neither is read.
    write_log(
        &vault,
        "closed-foo.jsonl",
        &[archive::archive_line(&stray).unwrap()],
    );
    write_log(
        &vault,
        "closed-2026-11.jsonl",
        &[archive::archive_line(&stray).unwrap()],
    );

    assert!(
        archive::read_archived(&vault, &stray.id).unwrap().is_none(),
        "a file outside the exact pattern is never read"
    );
    let unexpected = archive::unexpected_closed_archive_files(&vault);
    let names: Vec<String> = unexpected
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["closed-2026-11.jsonl", "closed-foo.jsonl"],
        "every stray matching closed*.jsonl is reported"
    );
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(
        findings.iter().any(|finding| {
            finding.kind == ArchiveFindingKind::UnexpectedArchiveFile
                && finding
                    .path
                    .file_name()
                    .is_some_and(|name| name == "closed-foo.jsonl")
        }),
        "doctor reports the stray: {findings:?}"
    );
    assert!(
        archive::closed_effective_records(&vault)
            .unwrap()
            .iter()
            .all(|record| record.id != stray.id),
        "the stray's record never enters the fold"
    );
    assert!(
        archive::read_archived(&vault, &known.id).unwrap().is_some(),
        "the well-formed log still reads"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn verify_refuses_a_stray_closed_file_it_never_reads() {
    let vault = temp_vault("segments-verify-stray");
    let issue = create_and_close(&vault, "Stray verify", "done");
    write_log(
        &vault,
        "closed-foo.jsonl",
        &[archive::archive_line(&issue).unwrap()],
    );
    let stray = archive_path(&vault, "closed-foo.jsonl");

    let error = archive::verify_archives(&vault, Some(&stray)).unwrap_err();
    assert!(
        matches!(error, archive::ArchiveError::Usage(_)),
        "a stray is refused, never verified: {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("UnexpectedArchiveFile"),
        "the refusal names the discovery diagnostic: {message}"
    );
    assert!(message.contains("closed-foo.jsonl"), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn verify_accepts_the_logical_current_when_the_current_file_is_absent() {
    let vault = temp_vault("segments-verify-segment-only");
    let issue = close_into_segment(&vault, "closed-2026-10-001.jsonl", "Segment-only verify");
    let comment = archive::delta_line(
        &issue.id,
        "2026-09-02T10:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "verify comment".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    write_log(&vault, "closed-2026-11-001.jsonl", &[comment]);
    let current = archive_path(&vault, "closed.jsonl");
    assert!(!current.is_file(), "the fixture has no current file");

    let report = archive::verify_archives(&vault, Some(&current))
        .expect("the canonical name addresses its own log");
    assert_eq!(
        report.logs.len(),
        2,
        "the whole logical log verifies: {:?}",
        report.logs
    );
    assert!(report.findings.is_empty(), "{:?}", report.findings);

    // A name that addresses nothing stays a loud usage error.
    let missing = archive_path(&vault, "closed-2029-01-001.jsonl");
    let error = archive::verify_archives(&vault, Some(&missing)).unwrap_err();
    assert!(
        matches!(error, archive::ArchiveError::Usage(_)),
        "{error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// rotation at the append seam: `archive.segment.max_bytes`
//
// The bound is an invariant of the write seam, not a state a caller must
// remember to check: any append that would take the current file past the
// bound seals whole lines into ordered segments first. `0` is a
// first-class disabled mode (one unbounded log, no segment ever created).
// ---------------------------------------------------------------------------

/// The default seal bound: sized for editor and diff-view renderability.
const SEAL_BOUND: u64 = 5_242_880;

/// Append one valid record through the public, lock-acquiring seam.
fn append_closed_line(vault: &Vault, line: &str) {
    nask_core::edit_batch::append_archive_line(vault, std::path::Path::new("closed.jsonl"), line)
        .expect("the append seam accepts a valid record");
}

/// Every `closed*.jsonl` file of the vault's global archive in fold order
/// (segments ascending, then the current) — a plain name sort, which is
/// exactly the fold order the `-` separator guarantees.
fn closed_files(vault: &Vault) -> Vec<std::path::PathBuf> {
    let dir = vault.issues_dir().join(".archive");
    let mut files: Vec<std::path::PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("closed") && name.to_ascii_lowercase().ends_with(".jsonl")
                })
        })
        .collect();
    files.sort();
    files
}

/// A valid snapshot line whose canonical JSONL form is exactly
/// `target_bytes` bytes including its terminating newline. Padding the
/// body is byte-for-byte (ASCII, no escapes), so the target is hit
/// exactly.
fn fixture_line(template: &nask_core::issue::Issue, id: &str, target_bytes: u64) -> String {
    let mut issue = template.clone();
    issue.id = id.to_string();
    let base = u64::try_from(archive::archive_line(&issue).unwrap().len()).unwrap() + 1;
    assert!(
        target_bytes > base,
        "target {target_bytes} B must exceed the {base} B base line"
    );
    let pad = usize::try_from(target_bytes - base).unwrap();
    issue.body.push_str(&"x".repeat(pad));
    let line = archive::archive_line(&issue).unwrap();
    assert_eq!(
        u64::try_from(line.len()).unwrap() + 1,
        target_bytes,
        "the fixture line must be exactly its target size"
    );
    line
}

/// The effective record set of the closed archive as canonical lines —
/// the fold identity a seal must never change.
fn effective_lines(vault: &Vault) -> Vec<String> {
    archive::closed_effective_records(vault)
        .unwrap()
        .iter()
        .map(|issue| archive::archive_line(issue).unwrap())
        .collect()
}

#[test]
fn bound_zero_is_accepted() {
    let config = ArchiveConfig::load_from_config("archive:\n  segment:\n    max_bytes: 0\n")
        .expect("0 disables rotation and is a supported configuration");
    assert_eq!(config.segment_max_bytes, 0);
}

#[test]
fn bound_below_the_floor_is_rejected() {
    for bound in [1, 4095] {
        let error = ArchiveConfig::load_from_config(&format!(
            "archive:\n  segment:\n    max_bytes: {bound}\n"
        ))
        .expect_err("a bound below one page is a typo-class value");
        let message = error.to_string();
        assert!(
            message.contains("4096"),
            "the refusal names the floor: {message}"
        );
        assert!(
            message.contains(&format!("{bound}")),
            "the refusal names the rejected value: {message}"
        );
    }
    // The floor itself is valid.
    let floor = ArchiveConfig::load_from_config("archive:\n  segment:\n    max_bytes: 4096\n")
        .expect("4096 is the floor, and the floor is allowed");
    assert_eq!(floor.segment_max_bytes, 4096);
}

#[test]
fn default_segment_bound_is_five_mebibytes() {
    let defaults = ArchiveConfig::load_from_config("version: \"1\"\nprefix: NASK\n").unwrap();
    assert_eq!(defaults.segment_max_bytes, SEAL_BOUND);

    // The key is strict about its shape: a negative, a float, a string, a
    // list, and an unknown child all refuse loudly.
    for bad in [
        "archive:\n  segment:\n    max_bytes: -1\n",
        "archive:\n  segment:\n    max_bytes: 1.5\n",
        "archive:\n  segment:\n    max_bytes: nope\n",
        "archive:\n  segment:\n    max_bytes: [1]\n",
        "archive:\n  segment:\n    max_size: 4096\n",
        "archive:\n  segment: nope\n",
    ] {
        assert!(
            ArchiveConfig::load_from_config(bad).is_err(),
            "{bad:?} must refuse loudly"
        );
    }
}

#[test]
fn segment_bound_is_registered_and_in_the_schema() {
    use nask_core::config::{self, ConfigDomain, ConfigKind, ConfigSetAbility, ConfigStrictness};
    let entry = config::find_entry("archive.segment.max_bytes")
        .expect("the bound is a registered archive key");
    assert_eq!(entry.domain, ConfigDomain::Archive);
    assert_eq!(entry.kind, ConfigKind::Int);
    assert_eq!(entry.default, Some("5242880"));
    assert_eq!(entry.strictness, ConfigStrictness::Fatal);
    assert_eq!(entry.set_ability, ConfigSetAbility::Set);

    let schema = nask_core::editor::nask_yaml_json_schema();
    let segment = &schema["properties"]["archive"]["properties"]["segment"];
    assert_eq!(segment["type"], "object");
    assert_eq!(segment["additionalProperties"], false);
    let bound = &segment["properties"]["max_bytes"];
    assert_eq!(
        bound["anyOf"],
        serde_json::json!([
            {"const": 0},
            {"type": "integer", "minimum": 4096},
        ]),
        "the schema admits exactly the two supported forms: {bound}"
    );

    // Both first-class modes load, and the effective view carries the
    // resolved bound.
    let vault = temp_vault("segment-schema");
    for (yaml, expected) in [
        ("archive:\n  segment:\n    max_bytes: 0\n", 0),
        ("archive:\n  segment:\n    max_bytes: 4096\n", 4096),
        ("archive:\n  segment:\n    max_bytes: 5242880\n", 5_242_880),
    ] {
        set_archive_config(&vault, yaml.trim_end());
        let findings = nask_core::config::validate_text(&vault, yaml, &[]);
        assert!(
            findings.is_empty(),
            "{yaml:?} must validate cleanly: {findings:?}"
        );
        let effective = nask_core::config::effective(&vault, &[], &[]).unwrap();
        assert_eq!(effective.archive.segment_max_bytes, expected);
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn seal_keeps_every_file_at_or_under_the_bound() {
    let vault = temp_vault("seal-bound");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Seal template", "done");
    fs::write(archive_path(&vault, "closed.jsonl"), "").unwrap();

    // 120 lines of 300 B: ~36 KB, far past a 4096 B bound.
    let mut expected = String::new();
    for n in 0..120 {
        let line = fixture_line(&template, &format!("NASK-{n:06}"), 600);
        expected.push_str(&line);
        expected.push('\n');
        append_closed_line(&vault, &line);
    }

    let files = closed_files(&vault);
    assert!(
        files.len() > 2,
        "a 4096 B bound on 36 KB of records must have sealed segments: {files:?}"
    );
    for file in &files {
        let bytes = fs::metadata(file).unwrap().len();
        assert!(
            bytes <= 4096,
            "{} is {bytes} B, over the 4096 B bound",
            file.display()
        );
    }
    // Fold order — segments ascending, then the current — still carries
    // every line, in order, with nothing split or lost.
    let mut actual = String::new();
    for file in &files {
        actual.push_str(&fs::read_to_string(file).unwrap());
    }
    assert_eq!(actual, expected, "the sealed log set is byte-preserving");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rotation_disabled_keeps_one_unbounded_log() {
    let vault = temp_vault("seal-off");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 0");
    let template = create_and_close(&vault, "Off template", "done");

    // A current file well past the default bound: `0` means no bound.
    let lines: Vec<String> = (0..700)
        .map(|n| fixture_line(&template, &format!("NASK-{n:06}"), 9000))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);
    let before = fs::metadata(archive_path(&vault, "closed.jsonl"))
        .unwrap()
        .len();
    assert!(before > SEAL_BOUND, "the fixture is over the default bound");

    append_closed_line(&vault, &fixture_line(&template, "NASK-off001", 600));

    let files = closed_files(&vault);
    assert_eq!(
        files,
        vec![archive_path(&vault, "closed.jsonl")],
        "0 disables rotation: no segment is ever created"
    );
    let after = fs::metadata(archive_path(&vault, "closed.jsonl"))
        .unwrap()
        .len();
    assert!(
        after > before && after > SEAL_BOUND,
        "one file grows as large as it needs to: {before} -> {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rotation_enabled_after_off_seals_on_the_next_write() {
    let vault = temp_vault("seal-on-after-off");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 0");
    let template = create_and_close(&vault, "Enable template", "done");
    fs::write(archive_path(&vault, "closed.jsonl"), "").unwrap();

    for n in 0..60 {
        append_closed_line(
            &vault,
            &fixture_line(&template, &format!("NASK-{n:06}"), 600),
        );
    }
    assert_eq!(
        closed_files(&vault).len(),
        1,
        "rotation off: the log is the one current file"
    );

    // Flip the bound on: the NEXT write is bounded, with no other trigger.
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    append_closed_line(&vault, &fixture_line(&template, "NASK-late01", 600));

    let files = closed_files(&vault);
    assert!(
        files.len() > 1,
        "the next write seals the over-bound current: {files:?}"
    );
    assert!(
        files.iter().any(|file| file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("closed-"))),
        "a segment was created: {files:?}"
    );
    for file in &files {
        let bytes = fs::metadata(file).unwrap().len();
        assert!(bytes <= 4096, "{} is {bytes} B", file.display());
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_record_larger_than_the_bound_is_isolated_and_reported() {
    let vault = temp_vault("seal-overflow");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Overflow template", "done");
    fs::write(archive_path(&vault, "closed.jsonl"), "").unwrap();

    let normal = fixture_line(&template, "NASK-norm01", 600);
    append_closed_line(&vault, &normal);
    let big_id = "NASK-big001";
    let big = fixture_line(&template, big_id, 5000);
    append_closed_line(&vault, &big);

    // The oversized record is isolated in the current file — never split,
    // never truncated: exactly one intact line.
    let current = fs::read_to_string(archive_path(&vault, "closed.jsonl")).unwrap();
    assert_eq!(
        current.lines().count(),
        1,
        "the oversized record is alone in the current: {current:?}"
    );
    assert_eq!(current.lines().next(), Some(big.as_str()));
    assert!(
        u64::try_from(current.len()).unwrap() > 4096,
        "the isolated file legitimately exceeds the bound"
    );
    // The line before it was sealed, not lost.
    let segments: Vec<std::path::PathBuf> = closed_files(&vault)
        .into_iter()
        .filter(|path| path.file_name().and_then(|name| name.to_str()) != Some("closed.jsonl"))
        .collect();
    assert_eq!(
        segments.len(),
        1,
        "the small record was sealed alone: {segments:?}"
    );
    let segment = fs::read_to_string(&segments[0]).unwrap();
    assert_eq!(segment.lines().count(), 1);
    assert!(segment.contains("NASK-norm01"));

    // Reported: the record-level overflow finding names the file, the
    // record, and the bound.
    let findings = archive::archive_findings(&vault).unwrap();
    let overflow = findings
        .iter()
        .find(|finding| finding.kind == ArchiveFindingKind::SegmentOverflow)
        .unwrap_or_else(|| panic!("the overflow must be reported: {findings:?}"));
    assert_eq!(overflow.id.as_deref(), Some(big_id));
    assert_eq!(overflow.path, archive_path(&vault, "closed.jsonl"));
    let detail = &overflow.detail;
    assert!(detail.contains("4096"), "{detail}");
    assert!(
        !detail.contains("  "),
        "the operator-facing detail carries no runs of whitespace from a folded literal: \
         {detail:?}"
    );
    assert!(
        detail.contains("record") && detail.contains("cannot be split"),
        "it says the RECORD is over the bound and cannot be split: {detail}"
    );
    assert!(
        detail.contains("archive.segment.max_bytes"),
        "it names the bound's key: {detail}"
    );
    // One indivisible record is the RECORD-level case only: exactly one
    // finding for the current, and it names the record — no file-level
    // duplicate of the same fact.
    let current_findings: Vec<&archive::ArchiveFinding> = findings
        .iter()
        .filter(|finding| {
            finding.kind == ArchiveFindingKind::SegmentOverflow
                && finding.path == archive_path(&vault, "closed.jsonl")
        })
        .collect();
    assert_eq!(
        current_findings.len(),
        1,
        "one record, one finding: {current_findings:?}"
    );
    assert_eq!(current_findings[0].id.as_deref(), Some(big_id));

    // The next write moves the oversized record into its own file: it is
    // isolated wherever it sits, never merged with a later record.
    append_closed_line(&vault, &fixture_line(&template, "NASK-after1", 600));
    let oversized: Vec<std::path::PathBuf> = closed_files(&vault)
        .into_iter()
        .filter(|path| {
            fs::read_to_string(path)
                .is_ok_and(|text| text.contains(big_id) && text.lines().count() == 1)
        })
        .collect();
    assert_eq!(
        oversized.len(),
        1,
        "the oversized record is alone in exactly one file: {:?}",
        closed_files(&vault)
    );
    assert!(
        fs::read_to_string(archive_path(&vault, "closed.jsonl"))
            .unwrap()
            .contains("NASK-after1"),
        "the later record landed in the current file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn seal_crash_between_chunk_and_current_leaves_a_duplicate_superset_and_converges() {
    let vault = temp_vault("seal-crash");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Crash template", "done");

    // A small durable record set, and the bytes a crash would leave
    // behind: the segments renamed, the current not yet replaced.
    let lines: Vec<String> = (0..40)
        .map(|n| fixture_line(&template, &format!("NASK-{n:06}"), 600))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);
    let pre_seal = fs::read(archive_path(&vault, "closed.jsonl")).unwrap();
    let fold_before = effective_lines(&vault);

    // The clean run: one append triggers the seal.
    let clean_extra = fixture_line(&template, "NASK-extra1", 600);
    append_closed_line(&vault, &clean_extra);
    let fold_after_clean = effective_lines(&vault);
    assert_ne!(
        fold_before, fold_after_clean,
        "the appended record joined the fold"
    );

    // The crash interleaving: every chunk is present, the current still
    // holds the whole pre-seal content (duplicate superset).
    fs::write(archive_path(&vault, "closed.jsonl"), &pre_seal).unwrap();
    let duplicates = closed_files(&vault);
    assert!(duplicates.len() > 1, "chunks exist beside the current");
    assert_eq!(
        effective_lines(&vault),
        fold_before,
        "the current is last in fold order, so its copies win: the fold is unchanged"
    );

    // Convergence: the retried write seals again and lands the same fold.
    append_closed_line(&vault, &clean_extra);
    assert_eq!(
        effective_lines(&vault),
        fold_after_clean,
        "a re-run converges on the same effective record set"
    );
    for file in closed_files(&vault) {
        let bytes = fs::metadata(&file).unwrap().len();
        assert!(bytes <= 4096, "{} is {bytes} B", file.display());
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn seal_emits_no_journal_ops() {
    let vault = temp_vault("seal-no-journal");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Journal template", "done");
    let pending = vault.root.join(".nask").join("index").join("pending.json");
    let _ = fs::remove_file(&pending);

    for n in 0..40 {
        append_closed_line(
            &vault,
            &fixture_line(&template, &format!("NASK-{n:06}"), 600),
        );
    }
    assert!(
        closed_files(&vault).len() > 1,
        "the fixture sealed at least once"
    );
    assert!(
        !pending.exists(),
        "a seal changes no effective record, so it emits no journal op: {}",
        fs::read_to_string(&pending).unwrap_or_default()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn seal_preserves_the_effective_record_set() {
    let vault = temp_vault("seal-fold-preserved");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Fold template", "done");

    // Snapshot + deltas per id, interleaved so at least one chain spans
    // the seal boundary.
    let mut lines: Vec<String> = Vec::new();
    for n in 0..6 {
        let id = format!("NASK-{n:06}");
        lines.push(fixture_line(&template, &id, 800));
        lines.push(delta_fn(
            &archive::DeltaAction::CommentAdd {
                body: "sealed comment".to_string(),
                author: "tester".to_string(),
                reply_to: None,
            },
            &id,
            "2026-08-05T01:00:00Z",
        ));
        lines.push(fixture_line(&template, &id, 800));
    }
    write_log(&vault, "closed.jsonl", &lines);
    let before = effective_lines(&vault);

    // One append crosses the bound and seals the whole file.
    append_closed_line(&vault, &fixture_line(&template, "NASK-push01", 600));

    let files = closed_files(&vault);
    assert!(files.len() > 2, "the log spans several files: {files:?}");
    let after: Vec<String> = archive::closed_effective_records(&vault)
        .unwrap()
        .iter()
        .filter(|issue| issue.id != "NASK-push01")
        .map(|issue| archive::archive_line(issue).unwrap())
        .collect();
    assert_eq!(
        after, before,
        "every id resolves to the same effective record after the seal"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A seal's UTC instant for the deterministic `seal_log` entry point.
fn seal_at(stamp: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(stamp)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

/// A log shaped like the live archive: 1099 lines / 10,677,728 bytes split
/// 629 / 459 / 11 at a 5 MiB bound, with the exact chunk byte totals the
/// design measured (5,237,878 + 5,109,792 + 330,058).
fn write_live_shaped_log(vault: &Vault, template: &nask_core::issue::Issue) -> String {
    let mut sizes: Vec<u64> = Vec::with_capacity(1099);
    // 629 lines / 5,237,878 B — the next chunk line would not fit.
    sizes.extend(std::iter::repeat_n(8_328, 628));
    sizes.push(7_894);
    // 459 lines / 5,109,792 B.
    sizes.extend(std::iter::repeat_n(11_134, 458));
    sizes.push(10_420);
    // 11 lines / 330,058 B, led by a line large enough that the chunker
    // must close the second segment instead of packing it.
    sizes.push(140_000);
    sizes.extend(std::iter::repeat_n(19_006, 9));
    sizes.push(19_004);
    assert_eq!(sizes.len(), 1099);
    assert_eq!(sizes.iter().sum::<u64>(), 10_677_728);

    let mut text = String::new();
    for (index, size) in sizes.into_iter().enumerate() {
        text.push_str(&fixture_line(template, &format!("NASK-{index:06}"), size));
        text.push('\n');
    }
    write_log(
        vault,
        "closed.jsonl",
        &text.lines().map(str::to_string).collect::<Vec<_>>(),
    );
    text
}

#[test]
fn seal_splits_an_oversized_current_into_ordered_chunks() {
    let vault = temp_vault("seal-split");
    let template = create_and_close(&vault, "Split template", "done");
    let original = write_live_shaped_log(&vault, &template);

    let current = archive_path(&vault, "closed.jsonl");
    let report = archive::seal_log(&vault, &current, seal_at("2026-11-17T12:00:00Z")).unwrap();
    assert_eq!(report.period, "2026-11");
    assert_eq!(report.ordinals, vec![1, 2]);
    assert_eq!(report.lines, 629 + 459);
    assert_eq!(report.bytes, 5_237_878 + 5_109_792);
    assert!(report.overflow.is_empty(), "{:?}", report.overflow);

    let first = archive_path(&vault, "closed-2026-11-001.jsonl");
    let second = archive_path(&vault, "closed-2026-11-002.jsonl");
    assert_eq!(report.files, vec![first.clone(), second.clone()]);
    assert_eq!(fs::metadata(&first).unwrap().len(), 5_237_878);
    assert_eq!(fs::read_to_string(&first).unwrap().lines().count(), 629);
    assert_eq!(fs::metadata(&second).unwrap().len(), 5_109_792);
    assert_eq!(fs::read_to_string(&second).unwrap().lines().count(), 459);
    assert_eq!(fs::metadata(&current).unwrap().len(), 330_058);
    assert_eq!(fs::read_to_string(&current).unwrap().lines().count(), 11);

    // Byte total preserved, fold order preserved, nothing over the bound.
    let files = closed_files(&vault);
    let mut rebuilt = String::new();
    let mut total = 0u64;
    for file in &files {
        let bytes = fs::metadata(file).unwrap().len();
        assert!(bytes <= SEAL_BOUND, "{} is {bytes} B", file.display());
        total += bytes;
        rebuilt.push_str(&fs::read_to_string(file).unwrap());
    }
    assert_eq!(total, 10_677_728, "the byte total is preserved exactly");
    assert_eq!(rebuilt, original, "the ordered log set is byte-preserving");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn seal_names_segments_by_period_and_ordinal() {
    let vault = temp_vault("seal-ordinals");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Ordinal template", "done");
    // The records carry the template's close date (2026-08-04); the
    // segment period must be the SEAL's UTC month, not theirs.
    let lines: Vec<String> = (0..8)
        .map(|n| fixture_line(&template, &format!("NASK-{n:06}"), 600))
        .collect();
    let current = archive_path(&vault, "closed.jsonl");

    let seal = |stamp: &str| {
        write_log(&vault, "closed.jsonl", &lines);
        archive::seal_log(&vault, &current, seal_at(stamp)).unwrap()
    };

    let november = seal("2026-11-05T00:00:00Z");
    assert_eq!(november.period, "2026-11");
    assert_eq!(november.ordinals, vec![1]);
    assert_eq!(
        november.files,
        vec![archive_path(&vault, "closed-2026-11-001.jsonl")]
    );

    let later_in_november = seal("2026-11-20T00:00:00Z");
    assert_eq!(later_in_november.ordinals, vec![2]);
    assert_eq!(
        later_in_november.files,
        vec![archive_path(&vault, "closed-2026-11-002.jsonl")]
    );

    let december = seal("2026-12-01T00:00:00Z");
    assert_eq!(december.period, "2026-12");
    assert_eq!(december.ordinals, vec![1], "a new month starts at 001");
    assert_eq!(
        december.files,
        vec![archive_path(&vault, "closed-2026-12-001.jsonl")]
    );

    // A restart mid-month keeps counting from the directory: the ordinals
    // are derived, never remembered. Its clock now reads an earlier month
    // than the newest segment (the December seal wrote one), so the period
    // is CLAMPED to December — a seal may never move the fold backwards.
    let restarted = Vault::discover(&vault.root).unwrap();
    write_log(&vault, "closed.jsonl", &lines);
    let after_restart =
        archive::seal_log(&restarted, &current, seal_at("2026-11-25T00:00:00Z")).unwrap();
    assert_eq!(after_restart.period, "2026-12");
    assert_eq!(after_restart.ordinals, vec![2]);
    assert_eq!(
        after_restart.files,
        vec![archive_path(&vault, "closed-2026-12-002.jsonl")]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn ordinal_exhaustion_degrades_and_the_write_still_commits() {
    let vault = temp_vault("seal-ordinal-exhausted");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Exhausted template", "done");
    let dir = vault.issues_dir().join(".archive");
    // The append seam seals under its own wall clock, and the seal clamps
    // its period to max(newest segment, now). Exhausting this month's and
    // next month's ordinal namespaces holds whichever period the clamp
    // selects, so a month rollover mid-test cannot free a fresh namespace.
    let now = chrono::Utc::now();
    let this_month = now.format("%Y-%m").to_string();
    let next_month = now
        .checked_add_months(chrono::Months::new(1))
        .unwrap()
        .format("%Y-%m")
        .to_string();
    for period in [&this_month, &next_month] {
        for ordinal in 1..=999 {
            fs::write(dir.join(format!("closed-{period}-{ordinal:03}.jsonl")), "").unwrap();
        }
    }

    // A month's name space is full. A size bound must never refuse a write
    // or lose a record: the append lands over the bound and reports it.
    let lines: Vec<String> = (0..8)
        .map(|n| fixture_line(&template, &format!("NASK-{n:06}"), 600))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);
    let overflow_line = fixture_line(&template, "NASK-exh001", 600);
    append_closed_line(&vault, &overflow_line);
    let current = archive_path(&vault, "closed.jsonl");
    assert!(
        fs::read_to_string(&current)
            .unwrap()
            .contains("NASK-exh001"),
        "the write commits over the bound instead of failing"
    );
    // The seal's own report names the over-bound current: no ordinal is
    // available, so nothing is sealed and everything stays in the file.
    let report = archive::seal_log(&vault, &current, now).unwrap();
    assert!(
        report.files.is_empty(),
        "no ordinal is available, so no segment is created: {report:?}"
    );
    let overflow = report
        .overflow
        .iter()
        .find(|overflow| overflow.path == current)
        .unwrap_or_else(|| panic!("the over-bound current is reported: {report:?}"));
    assert_eq!(overflow.bound, 4096);
    assert!(
        overflow.bytes > 4096,
        "the file holds what could not be sealed plus the write: {overflow:?}"
    );
    assert!(
        overflow.record_ids.iter().any(|id| id == "NASK-exh001"),
        "the written record is named: {overflow:?}"
    );
    assert!(
        fs::read_to_string(&current)
            .unwrap()
            .contains("NASK-exh001"),
        "the record is on disk — nothing is refused, split or truncated"
    );
    assert!(
        !dir.join(format!("closed-{}-1000.jsonl", report.period))
            .exists(),
        "no wrapped name"
    );

    // ... and the violation is no longer silent: the structural scan
    // reports the over-bound FILE. No individual record is over the bound
    // here, so this is the file-level half of SegmentOverflow — the state
    // the degraded seal leaves.
    let findings = archive::archive_findings(&vault).unwrap();
    let file_level = findings
        .iter()
        .find(|finding| {
            finding.kind == ArchiveFindingKind::SegmentOverflow
                && finding.path == current
                && finding.id.is_none()
                && finding.line == 0
        })
        .unwrap_or_else(|| panic!("the over-bound file is reported: {findings:?}"));
    assert!(
        file_level.detail.contains("4096"),
        "the file-level finding names the bound: {}",
        file_level.detail
    );
    assert!(
        !file_level.detail.contains("  "),
        "and carries no folded-literal whitespace: {:?}",
        file_level.detail
    );

    // The whole close flow commits too: the issue leaves issues/closed and
    // its record exists in the archive, so `nask issue archive` never has a
    // half-closed issue to recover.
    let issue = create_and_close(&vault, "Degraded close", "done");
    let markdown = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(
        !markdown.exists(),
        "the close compacted the markdown: {markdown:?}"
    );
    assert!(
        archive::read_closed_archived(&vault, &issue.id)
            .unwrap()
            .is_some(),
        "the record exists in the archive"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_backwards_clock_cannot_move_the_fold_backwards() {
    let vault = temp_vault("seal-clock-rollback");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Clock template", "done");
    let id = "NASK-clock1";
    let current = archive_path(&vault, "closed.jsonl");

    // The record's snapshot is sealed in DECEMBER.
    let mut lines = vec![fixture_line(&template, id, 800)];
    lines.extend((0..5).map(|n| fixture_line(&template, &format!("NASK-fill{n:02}"), 800)));
    write_log(&vault, "closed.jsonl", &lines);
    let first = archive::seal_log(&vault, &current, seal_at("2026-12-02T00:00:00Z")).unwrap();
    assert_eq!(first.period, "2026-12");
    assert_eq!(first.ordinals, vec![1]);

    // A later comment delta arrives, and the clock has moved BACK a month.
    let delta = archive::delta_line(
        id,
        "2026-12-03T00:00:00Z",
        &archive::DeltaAction::CommentAdd {
            body: "a delta after the rollback".to_string(),
            author: "tester".to_string(),
            reply_to: None,
        },
    )
    .unwrap();
    lines = vec![delta];
    lines.extend((0..5).map(|n| fixture_line(&template, &format!("NASK-more{n:02}"), 800)));
    write_log(&vault, "closed.jsonl", &lines);
    let second = archive::seal_log(&vault, &current, seal_at("2026-11-20T00:00:00Z")).unwrap();

    // The clamp: the seal continues the newest month present, never an
    // older one that would sort before the snapshot's segment.
    assert_eq!(
        second.period, "2026-12",
        "a backward clock may not emit an earlier period"
    );
    assert_eq!(second.ordinals, vec![2]);
    assert_eq!(
        second.files,
        vec![archive_path(&vault, "closed-2026-12-002.jsonl")]
    );

    // And the fold is intact: the delta still resolves onto its snapshot.
    let effective = archive::read_closed_archived(&vault, id)
        .unwrap()
        .expect("the record resolves across both segments");
    assert!(
        effective
            .comments
            .iter()
            .any(|comment| comment.body.contains("a delta after the rollback")),
        "the post-rollback delta still folds onto the record: {effective:?}"
    );
    let findings = archive::archive_findings(&vault).unwrap();
    assert!(
        !findings
            .iter()
            .any(|finding| finding.kind == ArchiveFindingKind::OrphanDelta),
        "no delta was orphaned by the rollback: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn seal_log_reports_a_trailing_record_over_the_bound() {
    let vault = temp_vault("seal-trailing-overflow");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Trailing template", "done");
    let big = fixture_line(&template, "NASK-tail001", 5000);
    write_log(&vault, "closed.jsonl", std::slice::from_ref(&big));

    let report = archive::seal_log(
        &vault,
        &archive_path(&vault, "closed.jsonl"),
        seal_at("2026-11-17T00:00:00Z"),
    )
    .unwrap();
    assert!(
        !report.sealed_anything(),
        "the single oversized record stays in the current: {report:?}"
    );
    assert_eq!(
        report.overflow.len(),
        1,
        "the exit path reports the breach instead of returning empty: {report:?}"
    );
    assert_eq!(
        report.overflow[0].path,
        archive_path(&vault, "closed.jsonl")
    );
    assert_eq!(report.overflow[0].bound, 4096);
    assert_eq!(report.overflow[0].bytes, 5000);
    assert_eq!(
        report.overflow[0].record_ids,
        vec!["NASK-tail001".to_string()]
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Set-scoped compaction: one decision per logical log
// ---------------------------------------------------------------------------

/// A comment delta for `id`, folding onto a snapshot in an earlier file.
fn comment_delta(id: &str, at: &str) -> String {
    archive::delta_line(
        id,
        at,
        &archive::DeltaAction::CommentAdd {
            body: "a note".to_string(),
            author: "sabafshin".to_string(),
            reply_to: None,
        },
    )
    .unwrap()
}

/// The one logical closed log of `vault` (the global `.archive/`).
fn global_closed_log(vault: &Vault) -> archive::ClosedLog {
    let mut logs = archive::all_closed_logs(vault);
    assert_eq!(logs.len(), 1, "the fixture holds one closed log: {logs:?}");
    logs.remove(0)
}

/// The set-level chop of `vault`'s one logical closed log: one report per
/// rewritten file, empty when the chop changes nothing.
fn compact_global_log(vault: &Vault) -> Vec<archive::CompactReport> {
    archive::compact_closed_log(vault, &global_closed_log(vault)).unwrap()
}

#[test]
fn dirty_ratio_in_log_is_set_scoped() {
    let vault = temp_vault("set-ratio");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Ratio template", "done");
    let snapshots: Vec<String> = ["A", "B", "C", "D"]
        .iter()
        .map(|suffix| fixture_line(&template, &format!("NASK-set0000{suffix}"), 600))
        .collect();
    // The snapshots live in one segment; a following segment carries a
    // single delta for one of them — the delta-only file the per-file
    // ratio reads as 1.000 dirty.
    write_log(&vault, "closed-2026-10-001.jsonl", &snapshots);
    write_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[comment_delta("NASK-set0000A", "2026-11-02T00:00:00Z")],
    );
    // The close flow left the template's own snapshot in the current; the
    // fixture owns the whole set, so clear it.
    write_log(&vault, "closed.jsonl", &[]);

    let delta_only = archive_path(&vault, "closed-2026-11-001.jsonl");
    assert!(
        delta_only.is_file(),
        "the fixture keeps the delta in its own segment"
    );

    let log = global_closed_log(&vault);
    assert_eq!(log.segments().len(), 2);
    let ratio = archive::dirty_ratio_in_log(&log).unwrap();
    assert!(
        (ratio - 0.2).abs() < 1e-9,
        "the set ratio counts one dirty line out of five, got {ratio}"
    );
    let threshold = archive::doctor_compact_threshold(&ArchiveConfig::default());
    assert!(
        ratio <= threshold,
        "one delta in a snapshot set is not a compaction signal: {ratio} vs {threshold}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_state_reports_superseded_lines_at_a_low_ratio() {
    let vault = temp_vault("state-superseded");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "State template", "done");
    let line = |id: &str| fixture_line(&template, id, 600);
    // One superseded snapshot among six lines: the ratio is 1/6, far below
    // the 0.5 threshold, and the chop would drop exactly that line.
    write_log(
        &vault,
        "closed.jsonl",
        &[
            line("NASK-st0001"),
            line("NASK-st0001"),
            line("NASK-st0002"),
            line("NASK-st0003"),
            line("NASK-st0004"),
            line("NASK-st0005"),
        ],
    );
    let state = archive::archive_state(&vault, &vault.archive_config().unwrap()).unwrap();
    assert_eq!(state.logs.len(), 1, "{state:?}");
    let state = &state.logs[0];
    assert_eq!(state.superseded_lines, 1, "the chop drops one line");
    assert!(state.superseded_due(), "the reclaim term fires");
    assert!(
        !state.ratio_due(),
        "one superseded line in six is under the threshold: {} vs {}",
        state.dirty_ratio,
        state.threshold
    );
    assert!(
        state.due(),
        "the reclaim term alone is a total-trigger match"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn bound_term_is_independent_of_the_structural_term() {
    let vault = temp_vault("state-bound-independent");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Bound template", "done");
    // Six 1,200-byte records: the current file is over the bound and holds
    // more than one record — the file-level bound breach, which is the
    // bound term's input rather than a structural finding.
    let lines: Vec<String> = (0..6)
        .map(|index| fixture_line(&template, &format!("NASK-bd{index:04}"), 1200))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);

    let state = archive::archive_state(&vault, &vault.archive_config().unwrap()).unwrap();
    assert_eq!(state.logs.len(), 1, "{state:?}");
    let log = &state.logs[0];
    assert!(log.bound_due(), "the file is over the bound");
    assert!(
        log.findings
            .iter()
            .any(archive::ArchiveFinding::is_repairable_bound_breach),
        "the file-level breach is reported: {:?}",
        log.findings
    );
    assert!(
        !log.structural_due(),
        "the bound breach is not a structural finding: {:?}",
        log.findings
    );
    assert!(log.due(), "the bound term alone keeps the union due");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn compaction_leaves_an_unchanged_file_untouched() {
    let vault = temp_vault("compact-unchanged");
    let template = create_and_close(&vault, "Unchanged template", "done");
    let lines: Vec<String> = ["A", "B"]
        .iter()
        .map(|suffix| fixture_line(&template, &format!("NASK-keep000{suffix}"), 600))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);
    let path = archive_path(&vault, "closed.jsonl");
    let before_bytes = fs::read(&path).unwrap();
    let before_mtime = fs::metadata(&path).unwrap().modified().unwrap();

    let reports = compact_global_log(&vault);
    assert!(
        reports.is_empty(),
        "a canonical log rewrites no file: {reports:?}"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        before_bytes,
        "a canonical file is not rewritten"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().modified().unwrap(),
        before_mtime,
        "a canonical file keeps its mtime (no churn on the sealed set)"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn compact_closed_log_drops_cross_segment_supersession() {
    let vault = temp_vault("set-compact");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Set compact template", "done");
    let line = |id: &str| fixture_line(&template, id, 600);
    // A re-snapshot chain per id across three files: every per-file ratio
    // is 0.000, so only the set-scoped chop can reclaim the two earlier
    // snapshots (the fold already skips them).
    write_log(
        &vault,
        "closed-2026-10-001.jsonl",
        &[line("NASK-set0000A"), line("NASK-set0000B")],
    );
    write_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[line("NASK-set0000A"), line("NASK-set0000B")],
    );
    write_log(
        &vault,
        "closed.jsonl",
        &[line("NASK-set0000A"), line("NASK-set0000B")],
    );
    let log = global_closed_log(&vault);
    let before = effective_lines(&vault);

    let reports = archive::compact_closed_log(&vault, &log).unwrap();
    assert_eq!(
        reports.len(),
        2,
        "both superseded segments are rewritten: {reports:?}"
    );
    for report in &reports {
        assert_eq!(report.before_lines, 2, "{report:?}");
        assert_eq!(
            report.after_lines, 0,
            "fold-invisible lines are dropped: {report:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(archive_path(&vault, "closed-2026-10-001.jsonl")).unwrap(),
        "",
        "the superseded segment is left empty, not deleted"
    );
    assert_eq!(
        effective_lines(&vault),
        before,
        "compaction never changes the effective record set"
    );

    // A second pass finds nothing to do: every file is unchanged.
    let again = archive::compact_closed_log(&vault, &global_closed_log(&vault)).unwrap();
    assert!(again.is_empty(), "the set chop is idempotent: {again:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn plan_seal_matches_the_real_seal() {
    let vault = temp_vault("seal-plan");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Plan template", "done");
    let sizes: [u64; 7] = [3000, 3000, 3000, 1000, 1000, 1000, 1500];
    let lines: Vec<String> = sizes
        .iter()
        .enumerate()
        .map(|(index, size)| fixture_line(&template, &format!("NASK-plan{index:05}"), *size))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);

    let current = archive_path(&vault, "closed.jsonl");
    let stamp = seal_at("2026-11-17T00:00:00Z");
    let before_bytes = fs::read(&current).unwrap();
    let before_mtime = fs::metadata(&current).unwrap().modified().unwrap();
    let plan = archive::plan_seal(&vault, &current, stamp).unwrap();
    assert!(
        !plan.files.is_empty(),
        "the plan sees the over-bound current"
    );
    assert_eq!(
        fs::read(&current).unwrap(),
        before_bytes,
        "planning writes nothing"
    );
    assert_eq!(
        fs::metadata(&current).unwrap().modified().unwrap(),
        before_mtime,
        "planning does not touch the file"
    );

    let report = archive::seal_log(&vault, &current, stamp).unwrap();
    assert_eq!(
        report.files, plan.files,
        "the plan names the segments the seal creates"
    );
    assert_eq!(
        report.lines, plan.lines,
        "the plan counts the lines that move"
    );
    assert_eq!(
        report.bytes, plan.bytes,
        "the plan counts the bytes that move"
    );
    assert_eq!(
        fs::read_to_string(&current).unwrap().lines().count(),
        plan.remainder_lines,
        "the plan states what stays in the current file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_observability_reports_size_bound_seals_and_residue() {
    let vault = temp_vault("observability");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");

    let sealed = create_and_close(&vault, "Sealed record", "done");
    let current = create_and_close(&vault, "Current record", "done");
    let mut residue = create_and_close(&vault, "Residue record", "done");
    residue.status = IssueStatus::InProgress;
    write_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[archive::archive_line(&sealed).unwrap()],
    );
    write_log(
        &vault,
        "closed.jsonl",
        &[
            archive::archive_line(&current).unwrap(),
            archive::archive_line(&residue).unwrap(),
        ],
    );

    let config = vault.archive_config().unwrap();
    let obs = archive::archive_observability(&vault, &config, 7).unwrap();
    assert_eq!(
        obs.markdown_issues, 7,
        "the caller's markdown issue count is reported verbatim"
    );
    assert_eq!(obs.records, 3);
    assert_eq!(
        obs.records_by_status,
        vec![(IssueStatus::Closed, 2), (IssueStatus::InProgress, 1)],
        "status buckets sort by status name"
    );
    assert_eq!(obs.bound_bytes, 4096);
    assert!(obs.rotation_enabled);
    assert_eq!(obs.seal_count, 1, "one sealed segment file");
    assert_eq!(obs.residue_count, 1);
    assert_eq!(obs.residue_statuses, vec![IssueStatus::InProgress]);
    assert_eq!(obs.logs.len(), 1);
    let log = &obs.logs[0];
    assert_eq!(log.current, archive_path(&vault, "closed.jsonl"));
    assert_eq!(log.current_bytes, fs::metadata(&log.current).unwrap().len());
    assert_eq!(log.segments.len(), 1);
    assert_eq!(
        log.segments[0].path,
        archive_path(&vault, "closed-2026-11-001.jsonl")
    );
    assert_eq!(
        log.segments[0].bytes,
        fs::metadata(&log.segments[0].path).unwrap().len()
    );
    assert_eq!(log.bytes, log.current_bytes + log.segments[0].bytes);
    assert!(!log.over_bound);
    assert!(!log.segments[0].over_bound);
    assert_eq!(log.residue, 1);

    // Rotation off (`0`) disables the bound comparison.
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 0");
    let off_config = vault.archive_config().unwrap();
    let off = archive::archive_observability(&vault, &off_config, 0).unwrap();
    assert_eq!(off.bound_bytes, 0);
    assert!(!off.rotation_enabled);
    assert!(!off.logs[0].over_bound);
    assert!(!off.logs[0].segments[0].over_bound);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_observability_flags_an_over_bound_file_against_the_bound() {
    let vault = temp_vault("observability-bound");
    set_archive_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = create_and_close(&vault, "Over-bound template", "done");
    let lines: Vec<String> = (0..2)
        .map(|n| fixture_line(&template, &format!("NASK-ovr{n:04}"), 3000))
        .collect();
    write_log(&vault, "closed.jsonl", &lines);

    let config = vault.archive_config().unwrap();
    let obs = archive::archive_observability(&vault, &config, 0).unwrap();
    let log = &obs.logs[0];
    assert_eq!(log.current_bytes, fs::metadata(&log.current).unwrap().len());
    assert!(log.current_bytes > 4096);
    assert!(log.over_bound);
    assert_eq!(obs.seal_count, 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn list_archive_records_scope_selects_closed_trash_and_all() {
    let vault = temp_vault("list-scope");
    let closed = create_and_close(&vault, "Closed record", "done");
    let trashed = nask_core::issue::create_issue(&vault, "Trashed record", Some("body")).unwrap();
    nask_core::issue::delete_issue(&vault, &trashed.id).unwrap();
    let both = create_and_close(&vault, "Closed then deleted", "done");
    nask_core::issue::delete_issue(&vault, &both.id).unwrap();

    let closed_rows = archive::list_archive_records(&vault, &ArchiveListFilter::default()).unwrap();
    let closed_ids: Vec<String> = closed_rows.iter().map(|row| row.id.clone()).collect();
    assert_eq!(closed_ids.len(), 2, "{closed_ids:?}");
    assert!(closed_ids.contains(&closed.id));
    assert!(closed_ids.contains(&both.id));
    assert!(!closed_ids.contains(&trashed.id));
    for row in &closed_rows {
        assert!(row.log.ends_with("closed.jsonl"), "{}", row.log);
    }

    let trash_rows = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            scope: ArchiveScope::Trash,
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    let trash_ids: Vec<String> = trash_rows.iter().map(|row| row.id.clone()).collect();
    let trash_effective: Vec<String> = archive::trash_effective_records(&vault)
        .unwrap()
        .into_iter()
        .map(|issue| issue.id)
        .collect();
    assert_eq!(trash_ids, trash_effective);
    assert_eq!(trash_ids.len(), 2, "{trash_ids:?}");
    for row in &trash_rows {
        assert!(row.log.ends_with("trash.jsonl"), "{}", row.log);
    }

    let open_trash = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            scope: ArchiveScope::Trash,
            status: Some(IssueStatus::Open),
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert_eq!(open_trash.len(), 1);
    assert_eq!(
        open_trash[0].id, trashed.id,
        "selection filters apply to trash rows"
    );

    let all_rows = archive::list_archive_records(
        &vault,
        &ArchiveListFilter {
            scope: ArchiveScope::All,
            ..ArchiveListFilter::default()
        },
    )
    .unwrap();
    assert_eq!(all_rows.len(), 3, "{all_rows:?}");
    assert_eq!(
        all_rows.iter().filter(|row| row.id == both.id).count(),
        1,
        "a record in both logs appears once: {all_rows:?}"
    );
    let both_row = all_rows.iter().find(|row| row.id == both.id).unwrap();
    assert!(
        both_row.log.ends_with("trash.jsonl"),
        "the trash row is the terminal record and wins: {}",
        both_row.log
    );
    let trash_row = all_rows.iter().find(|row| row.id == trashed.id).unwrap();
    assert!(trash_row.log.ends_with("trash.jsonl"), "{}", trash_row.log);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_state_exposes_record_statuses_for_the_observability_block() {
    let vault = temp_vault("state-statuses");
    let template = create_and_close(&vault, "Status template", "done");
    fs::write(archive_path(&vault, "closed.jsonl"), "").unwrap();
    let mut closed = template.clone();
    closed.id = "NASK-aaa001".to_string();
    let mut residue = template;
    residue.id = "NASK-zzz001".to_string();
    residue.status = IssueStatus::InProgress;
    write_log(
        &vault,
        "closed.jsonl",
        &[
            archive::archive_line(&closed).unwrap(),
            archive::archive_line(&residue).unwrap(),
        ],
    );

    let config = vault.archive_config().unwrap();
    let state = archive::archive_state(&vault, &config).unwrap();
    assert_eq!(state.logs.len(), 1);
    let log = &state.logs[0];
    assert_eq!(
        log.record_statuses,
        vec![
            ("NASK-aaa001".to_string(), IssueStatus::Closed),
            ("NASK-zzz001".to_string(), IssueStatus::InProgress),
        ],
        "statuses arrive in id order, straight from the state walk"
    );
    assert_eq!(
        log.residue,
        vec![("NASK-zzz001".to_string(), IssueStatus::InProgress)],
        "residue is the same map filtered by the archive statuses"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_observability_counts_valid_records_through_a_corrupt_line() {
    let vault = temp_vault("observability-corrupt");
    let first = create_and_close(&vault, "First record", "done");
    let second = create_and_close(&vault, "Second record", "done");
    let mut residue = create_and_close(&vault, "Residue record", "done");
    residue.status = IssueStatus::InProgress;
    write_log(
        &vault,
        "closed.jsonl",
        &[
            archive::archive_line(&first).unwrap(),
            archive::archive_line(&second).unwrap(),
            archive::archive_line(&residue).unwrap(),
        ],
    );
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(archive_path(&vault, "closed.jsonl"))
        .unwrap();
    writeln!(file, "this is not a jsonl record").unwrap();
    drop(file);

    let config = vault.archive_config().unwrap();
    let state = archive::archive_state(&vault, &config).unwrap();
    let log = &state.logs[0];
    assert_eq!(
        log.record_statuses.len(),
        3,
        "the valid records survive the corrupt line: {:?}",
        log.record_statuses
    );
    assert_eq!(
        log.residue,
        vec![(residue.id, IssueStatus::InProgress)],
        "residue counts the valid residue record"
    );
    assert_eq!(
        log.superseded_lines, 0,
        "the strict index still declines over the corrupt log"
    );
    assert_eq!(log.dirty_ratio, 0.0);

    let obs = archive::archive_observability(&vault, &config, 0).unwrap();
    let effective = archive::closed_effective_records(&vault).unwrap();
    assert_eq!(
        obs.records,
        effective.len(),
        "the block matches the lenient read fold"
    );
    assert_eq!(obs.records, 3, "the block reports the valid records");
    assert_eq!(
        obs.records_by_status,
        vec![(IssueStatus::Closed, 2), (IssueStatus::InProgress, 1)]
    );
    assert_eq!(obs.residue_count, 1);
    assert_eq!(obs.residue_statuses, vec![IssueStatus::InProgress]);
    assert_eq!(obs.logs[0].residue, 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archive_log_stats_scope_selects_closed_trash_and_all() {
    let vault = temp_vault("stats-scope");
    create_and_close(&vault, "Closed record", "done");
    let live = nask_core::issue::create_issue(&vault, "Deleted record", Some("body")).unwrap();
    nask_core::issue::delete_issue(&vault, &live.id).unwrap();

    let closed = archive::archive_log_stats_in_scope(&vault, ArchiveScope::Closed).unwrap();
    assert_eq!(closed.len(), 1);
    assert!(closed[0].path.ends_with("closed.jsonl"));
    let trash = archive::archive_log_stats_in_scope(&vault, ArchiveScope::Trash).unwrap();
    assert_eq!(trash.len(), 1);
    assert!(trash[0].path.ends_with("trash.jsonl"));
    let all = archive::archive_log_stats_in_scope(&vault, ArchiveScope::All).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(archive::archive_log_stats(&vault, false).unwrap().len(), 1);
    assert_eq!(archive::archive_log_stats(&vault, true).unwrap().len(), 2);
    fs::remove_dir_all(&vault.root).ok();
}
