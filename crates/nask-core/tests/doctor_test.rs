// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doctor `updated`/History pairing-check tests, plus the dependency
//! cycle check.
//!
//! Contract under test:
//! - `nask vault doctor` reports a history-enabled doc whose frontmatter
//!   `updated` does not match the last `## History` entry (the managed-pair
//!   drift signature); the finding names the scope and is report-only.
//! - The same invariant holds for live issues: an issue's `updated_at`
//!   must match the last History entry, a hand-bumped `updated_at` is the
//!   reported drift, and an issue with no History entry (a fresh create)
//!   is skipped.
//! - A doc or issue written through the canonical write path never trips
//!   the check: the write path pairs one stamp across the auto History
//!   entry and the frontmatter field.
//! - The scope filter is the doc type's history toggle: a doc whose type
//!   declares `history: false` is never checked. Archived records (the
//!   compacted JSONL snapshots) stay out of scope — a drifted archived
//!   record is never scanned or flagged.
//! - The dependency cycle check reports non-self `blocked_by` / `blocks`
//!   cycles (multi-node cycles are legal writes); self-edges are the
//!   lint's report, never the doctor's.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::archive;
use nask_core::doc;
use nask_core::doctor::{DoctorOptions, doctor_run};
use nask_core::issue::{self, IssueStatus};
use nask_core::parse;
use nask_core::subtask;
use nask_core::vault::Vault;
use serde_yaml::Value;

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-doctor-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    Vault::init(&dir, "NASK").unwrap()
}

fn write_doc_sections_config(vault: &Vault, block: &str) {
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\n{block}\n",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
}

/// The rows of the pairing check's event (`ok` line when healthy, one
/// finding row per drifting doc otherwise).
fn pairing_rows(vault: &Vault) -> Vec<String> {
    let options = DoctorOptions {
        paths: &[],
        only: &[],
        fix: false,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    let run = doctor_run(vault, &options).unwrap();
    run.events
        .iter()
        .find(|event| event.id == "updated-history")
        .map(|event| event.lines.clone())
        .unwrap_or_default()
}

#[test]
fn doctor_reports_a_hand_bumped_updated_without_a_history_entry() {
    let vault = init_vault("pairing-drift");
    let doc = doc::create_doc(&vault, "doc", "Drifting", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();

    // The hand edit: bump `updated` alone; the History section keeps the
    // stamps the tool wrote.
    let bumped = parse::set_frontmatter_key(&text, "updated", "2030-01-02T03:04:05Z").unwrap();
    fs::write(&doc.path, bumped).unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        rows.iter().any(|row| row.contains("[PAIRING]")
            && row.contains("2030-01-02T03:04:05Z")
            && row.contains("postdates")),
        "the drifted pair is reported: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("history-enabled doc types")),
        "the finding documents its scope: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_passes_for_tool_written_docs() {
    let vault = init_vault("pairing-clean");
    let doc = doc::create_doc(&vault, "doc", "Clean", None).unwrap();
    let id = doc.field_str("id").unwrap();

    // A body edit, a frontmatter-only edit, and a no-op write — all
    // through the canonical write path.
    let text = fs::read_to_string(&doc.path).unwrap();
    let body_edit = format!("{text}\n\nAdditional paragraph.\n");
    let written = doc::write_doc_text(&vault, &id, &body_edit).unwrap();

    let text = fs::read_to_string(&written.path).unwrap();
    let frontmatter_edit =
        parse::set_frontmatter_key(&text, "description", "A revised description").unwrap();
    let written = doc::write_doc_text(&vault, &id, &frontmatter_edit).unwrap();

    let text = fs::read_to_string(&written.path).unwrap();
    doc::write_doc_text(&vault, &id, &text).unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        !rows.iter().any(|row| row.contains("[PAIRING]")),
        "a tool-written doc must not trip the pairing check: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("history-enabled doc types")),
        "the healthy line documents its scope: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_skips_docs_whose_type_disables_history() {
    let vault = init_vault("pairing-history-disabled");
    write_doc_sections_config(&vault, "doc_sections:\n  doc:\n    history: false\n");
    let doc = doc::create_doc(&vault, "doc", "No history", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();

    let bumped = parse::set_frontmatter_key(&text, "updated", "2030-01-02T03:04:05Z").unwrap();
    fs::write(&doc.path, bumped).unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        !rows.iter().any(|row| row.contains("[PAIRING]")),
        "a history-disabled type is out of scope: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_passes_for_a_foreign_doc_converted_by_import() {
    let vault = init_vault("pairing-import");
    let path = vault.docs_dir().join("foreign.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    // A foreign doc with a parseable last History entry and no `updated`:
    // the import writes the auto fields and leaves the body
    // byte-identical, so the filled `updated` must pair with that entry.
    fs::write(
        &path,
        "---\ntitle: \"Foreign\"\n---\n\nBody text.\n\n## History\n\n- 2026-01-01T00:00:00Z created\n",
    )
    .unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "the foreign doc must convert: {outcome:?}"
    );

    let text = fs::read_to_string(&path).unwrap();
    let parsed = parse::Document::parse(&text).unwrap();
    let Some(frontmatter) = parsed.frontmatter.as_ref() else {
        panic!("the import must add frontmatter: {text}");
    };
    let updated = frontmatter
        .get(Value::String("updated".to_string()))
        .and_then(Value::as_str);
    assert_eq!(
        updated,
        Some("2026-01-01T00:00:00Z"),
        "the filled `updated` pairs with the body's last History entry: {text}"
    );

    let rows = pairing_rows(&vault);
    assert!(
        !rows.iter().any(|row| row.contains("[PAIRING]")),
        "an imported doc must not trip the pairing check: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_reports_a_hand_bumped_updated_at_on_a_live_issue() {
    let vault = init_vault("pairing-issue-drift");
    let mut issue = issue::create_issue(&vault, "Drifting issue", None).unwrap();
    let now = issue::now_rfc3339();
    issue.set_status(IssueStatus::InProgress, &now).unwrap();
    let path = issue::write_issue(&vault, &issue).unwrap();

    // The hand edit: bump `updated_at` alone; the History section keeps
    // the stamps the tool wrote.
    let text = fs::read_to_string(&path).unwrap();
    let bumped = parse::set_frontmatter_key(&text, "updated_at", "2030-01-02T03:04:05Z").unwrap();
    fs::write(&path, bumped).unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        rows.iter().any(|row| row.contains("[PAIRING]")
            && row.contains(&issue.id)
            && row.contains("2030-01-02T03:04:05Z")
            && row.contains(&now)
            && row.contains("postdates")),
        "the drifted issue pair is reported: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_reports_but_never_repairs_a_drifting_issue() {
    let vault = init_vault("pairing-issue-fix");
    let mut issue = issue::create_issue(&vault, "Drifting issue", None).unwrap();
    issue
        .set_status(IssueStatus::InProgress, &issue::now_rfc3339())
        .unwrap();
    let path = issue::write_issue(&vault, &issue).unwrap();

    let text = fs::read_to_string(&path).unwrap();
    let bumped = parse::set_frontmatter_key(&text, "updated_at", "2030-01-02T03:04:05Z").unwrap();
    fs::write(&path, &bumped).unwrap();

    let options = DoctorOptions {
        paths: &[],
        only: &[],
        fix: true,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    let run = doctor_run(&vault, &options).unwrap();
    let rows: Vec<String> = run
        .events
        .iter()
        .find(|event| event.id == "updated-history")
        .map(|event| event.lines.clone())
        .unwrap_or_default();
    assert!(
        rows.iter().any(|row| row.contains("[PAIRING]")),
        "a fix run still reports the drift: {rows:?}"
    );
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(
        after, bumped,
        "the pairing class is report-only: the fix run must not touch the issue bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_passes_for_tool_written_issues() {
    let vault = init_vault("pairing-issue-clean");
    let mut issue = issue::create_issue(&vault, "Clean issue", None).unwrap();

    // create -> update -> subtask -> comment, every step through the
    // canonical write path: each pairs `updated_at` with its History
    // entry from one stamp.
    issue
        .set_status(IssueStatus::InProgress, &issue::now_rfc3339())
        .unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    let mut issue = issue::read_issue(&vault, &issue.id).unwrap();
    subtask::set_subtask(&mut issue, 1, true, None, &issue::now_rfc3339(), None).unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    let mut issue = issue::read_issue(&vault, &issue.id).unwrap();
    issue
        .add_comment("Looks right.", "tester", &issue::now_rfc3339(), None)
        .unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        !rows.iter().any(|row| row.contains("[PAIRING]")),
        "a tool-written issue must not trip the pairing check: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("live issues")),
        "the healthy line documents its scope: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_skips_issues_with_no_history_entry() {
    let vault = init_vault("pairing-issue-no-entry");
    let issue = issue::create_issue(&vault, "Fresh issue", None).unwrap();
    let path = issue::find_issue_path(&vault, &issue.id).unwrap();

    // The hand edit: bump `updated_at` on a fresh create. With no History
    // entry the pair cannot be judged from the bytes — the issue is
    // skipped, never flagged.
    let text = fs::read_to_string(&path).unwrap();
    let bumped = parse::set_frontmatter_key(&text, "updated_at", "2030-01-02T03:04:05Z").unwrap();
    fs::write(&path, bumped).unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        !rows.iter().any(|row| row.contains("[PAIRING]")),
        "an issue with no History entry is skipped: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_never_scans_archived_records() {
    let vault = init_vault("pairing-issue-archive");
    let mut issue = issue::create_issue(&vault, "Archived issue", None).unwrap();
    issue
        .set_status(IssueStatus::InProgress, &issue::now_rfc3339())
        .unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    // Close: the canonical write compacts the record into the JSONL
    // archive and removes the markdown.
    let mut issue = issue::read_issue(&vault, &issue.id).unwrap();
    issue
        .set_status(IssueStatus::Closed, &issue::now_rfc3339())
        .unwrap();
    let stamp = issue.updated_at.clone();
    issue::write_issue(&vault, &issue).unwrap();

    // Perturb the archived record: bump its `updated_at` alone, so the
    // record would be flagged if the check ever scanned the archive.
    let archive_path = archive::closed_archive_path(&vault);
    let record = fs::read_to_string(&archive_path).unwrap();
    let quoted = format!("\"updated_at\":\"{stamp}\"");
    assert!(
        record.contains(&quoted),
        "fixture: the archived record carries its `updated_at`: {record}"
    );
    let bumped = record.replacen(&quoted, "\"updated_at\":\"2030-01-02T03:04:05Z\"", 1);
    fs::write(&archive_path, bumped).unwrap();

    // A judgeable markdown twin inside the archive directory: frontmatter
    // `updated_at` plus a parseable `## History` entry whose stamps
    // disagree. Unlike the JSONL record — which yields no row even when
    // walked — this fixture would be flagged the moment the walk reaches
    // the directory, so the no-row assertion below is sensitive to the
    // hidden-entry exclusion rather than to the wording alone.
    let twin_path = archive_path.parent().unwrap().join("archived-twin.md");
    fs::write(
        &twin_path,
        "---\ntitle: \"Archived twin\"\nupdated_at: \"2030-01-02T03:04:05Z\"\n---\n\n\
         Body text.\n\n## History\n\n- 2026-01-01T00:00:00Z created\n",
    )
    .unwrap();

    let rows = pairing_rows(&vault);
    assert!(
        !rows.iter().any(|row| row.contains("[PAIRING]")),
        "archived records stay out of scope: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("archived records are out of scope")),
        "the healthy line documents the archived exclusion: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The rows of the dependency cycle check's event (`ok` line when
/// healthy, one finding row per cycle otherwise).
fn deps_rows(vault: &Vault) -> Vec<String> {
    let options = DoctorOptions {
        paths: &[],
        only: &[],
        fix: false,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    let run = doctor_run(vault, &options).unwrap();
    run.events
        .iter()
        .find(|event| event.id == "deps")
        .map(|event| event.lines.clone())
        .unwrap_or_default()
}

/// Set a string-list frontmatter field on an issue file directly — the
/// hand-edit scenario the check exists for.
fn set_list(path: &PathBuf, key: &str, ids: &[&str]) {
    let text = fs::read_to_string(path).unwrap();
    let value = Value::Sequence(
        ids.iter()
            .map(|id| Value::String((*id).to_string()))
            .collect(),
    );
    let out = parse::set_frontmatter_key(&text, key, value).unwrap();
    fs::write(path, out).unwrap();
}

#[test]
fn doctor_deps_check_passes_on_a_clean_vault() {
    let vault = init_vault("deps-clean");
    let rows = deps_rows(&vault);
    assert_eq!(rows, vec!["deps: ok".to_string()], "{rows:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_reports_non_self_dependency_cycles() {
    let vault = init_vault("deps-cycle");
    let a = issue::create_issue(&vault, "Alpha", None).unwrap();
    let b = issue::create_issue(&vault, "Beta", None).unwrap();
    let pa = issue::find_issue_path(&vault, &a.id).unwrap();
    let pb = issue::find_issue_path(&vault, &b.id).unwrap();
    set_list(&pa, "blocked_by", &[&b.id]);
    set_list(&pb, "blocked_by", &[&a.id]);

    let rows = deps_rows(&vault);
    assert!(
        rows.iter()
            .any(|row| row.contains("[BLOCKED-CYCLE]") && row.contains(" -> ")),
        "the cycle is reported with its path: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains(&a.id) && row.contains(&b.id)),
        "the finding names the cycle's nodes: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_does_not_report_self_edges() {
    let vault = init_vault("deps-self");
    let a = issue::create_issue(&vault, "Alpha", None).unwrap();
    let pa = issue::find_issue_path(&vault, &a.id).unwrap();
    set_list(&pa, "blocked_by", &[&a.id]);

    let rows = deps_rows(&vault);
    assert_eq!(
        rows,
        vec!["deps: ok".to_string()],
        "self-edges are the lint's report, never the doctor's: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// retired archive keys: the `archive` repair area removes them
// ---------------------------------------------------------------------------

/// A hand-written config carrying every retired archive key, with comments
/// and unrelated keys that the repair must leave byte-for-byte intact.
const RETIRED_ARCHIVE_CONFIG: &str = "# Hand-written vault config: comments survive the repair.\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\n# Index policy: keep the derived index warm.\nindex:\n  auto: true\narchive:\n  format: jsonl\n  archive_statuses: [closed]\n  hydrate_statuses: [closed] # inline comment\n  protected_statuses: [open, in_progress]\n  hard_limit: 1000\n  retention:\n    max_lines: 500\n    max_age_days: 30\ngraph:\n  stale_policy: notify\n";

/// The same file with only the retired keys removed.
const REPAIRED_ARCHIVE_CONFIG: &str = "# Hand-written vault config: comments survive the repair.\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\n# Index policy: keep the derived index warm.\nindex:\n  auto: true\narchive:\n  format: jsonl\n  archive_statuses: [closed]\n  hydrate_statuses: [closed] # inline comment\ngraph:\n  stale_policy: notify\n";

/// The archive area's events: every row it reported, in order.
fn archive_area_run(vault: &Vault, fix: bool, dry_run: bool) -> (Vec<String>, Vec<String>) {
    let options = DoctorOptions {
        paths: &[],
        only: &[nask_core::doctor::DoctorArea::Archive],
        fix,
        dry_run,
        skeleton_only: false,
        annotations: &[],
    };
    let run = doctor_run(vault, &options).unwrap();
    let mut rows = Vec::new();
    let mut repairs = Vec::new();
    for event in run
        .events
        .iter()
        .filter(|event| event.area == Some(nask_core::doctor::DoctorArea::Archive))
    {
        match event.kind {
            nask_core::doctor::DoctorEventKind::Repair => repairs.extend(event.lines.clone()),
            nask_core::doctor::DoctorEventKind::Check { .. } => rows.extend(event.lines.clone()),
        }
    }
    (rows, repairs)
}

#[test]
fn doctor_fix_removes_retired_archive_keys() {
    let vault = init_vault("retired-archive-keys");
    let path = vault.root.join(".nask").join("nask.yaml");
    fs::write(&path, RETIRED_ARCHIVE_CONFIG).unwrap();

    // Diagnose: every retired key is a finding naming its route.
    let (rows, _) = archive_area_run(&vault, false, false);
    for key in [
        "archive.hard_limit",
        "archive.protected_statuses",
        "archive.retention",
    ] {
        assert!(
            rows.iter()
                .any(|row| row.contains(key) && row.contains("retired")),
            "the finding must name {key}: {rows:?}"
        );
    }

    // A dry run plans each removal and writes nothing at all.
    let (_, planned) = archive_area_run(&vault, true, true);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        RETIRED_ARCHIVE_CONFIG,
        "a dry run must not write the config"
    );
    for key in [
        "archive.hard_limit",
        "archive.protected_statuses",
        "archive.retention",
    ] {
        assert!(
            planned.iter().any(|line| line.contains(key)),
            "the plan must name {key}: {planned:?}"
        );
    }

    // The fix removes exactly the retired keys; comments, ordering and
    // every unrelated key survive byte-for-byte.
    let (rows, repairs) = archive_area_run(&vault, true, false);
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after, REPAIRED_ARCHIVE_CONFIG, "repairs: {repairs:?}");
    assert!(
        rows.iter().all(|row| !row.contains("retired")),
        "the repair clears its findings: {rows:?}"
    );
    // The repaired config loads on every reader.
    let config = archive::ArchiveConfig::load_from_config(&after).unwrap();
    assert_eq!(config.archive_statuses, vec![IssueStatus::Closed]);

    // A second run is a no-op: no write, no repair row.
    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        after,
        "a second fix run must not rewrite the file"
    );
    assert!(
        repairs.is_empty(),
        "a second fix run has nothing to repair: {repairs:?}"
    );
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "the archive area is healthy after the repair: {rows:?}"
    );

    // Only the retired keys are gone: an `archive:` block left empty by the
    // removal is dropped whole (an empty mapping is not a valid config).
    let only = init_vault("retired-archive-only");
    let only_path = only.root.join(".nask").join("nask.yaml");
    fs::write(
        &only_path,
        "# keep this comment\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  hard_limit: 1000\nindex:\n  auto: false\n",
    )
    .unwrap();
    archive_area_run(&only, true, false);
    assert_eq!(
        fs::read_to_string(&only_path).unwrap(),
        "# keep this comment\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\nindex:\n  auto: false\n",
    );
    archive::ArchiveConfig::load_from_config(&fs::read_to_string(&only_path).unwrap()).unwrap();
    fs::remove_dir_all(&only.root).ok();
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// the retired-key repair is byte-preserving and completes in one run
// ---------------------------------------------------------------------------

/// Write a raw config and return its path.
fn write_raw_config(vault: &Vault, text: &str) -> PathBuf {
    let path = vault.root.join(".nask").join("nask.yaml");
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn doctor_fix_keeps_the_comment_after_a_removed_mapping() {
    let vault = init_vault("retired-comment-after-mapping");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  retention:\n    max_lines: 500\n# trailing comment - must survive\nindex:\n  auto: true\n",
    );
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.retention")),
        "{repairs:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n# trailing comment - must survive\nindex:\n  auto: true\n",
        "a comment after the removed mapping is not part of the node"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_keeps_the_comment_after_a_removed_block() {
    let vault = init_vault("retired-comment-after-block");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  hard_limit: 1000\n  retention:\n    max_lines: 500\n# trailing comment - must survive\nindex:\n  auto: true\n",
    );
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.iter().any(|row| row.contains("removed archive")),
        "{repairs:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\n# trailing comment - must survive\nindex:\n  auto: true\n",
        "a comment after the removed whole block survives"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_refuses_a_removal_that_would_dangle_an_alias() {
    let vault = init_vault("retired-dangling-alias");
    let before = "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: &hl 1000\nref: *hl\n";
    let path = write_raw_config(&vault, before);
    let (rows, _) = archive_area_run(&vault, true, false);
    assert!(
        rows.iter()
            .any(|row| row.contains("removing the retired keys failed")
                && row.contains("unparseable")),
        "the refusal names the unparseable result: {rows:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused repair writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_removes_the_comment_attached_above_a_retired_key() {
    let vault = init_vault("retired-leading-comment");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  # retention was meant as a safety net\n  retention:\n    max_lines: 500\nindex:\n  auto: true\n",
    );
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.retention")),
        "{repairs:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\nindex:\n  auto: true\n",
        "the comment attached directly above the removed key goes with it"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_completes_the_archive_area_in_one_run() {
    let vault = init_vault("retired-single-run");
    let issue = issue::create_issue(&vault, "Dirty log", Some("body")).unwrap();
    // Three superseded snapshots: dirty ratio 2/3, over the 0.5 threshold.
    let mut resnapped = issue.clone();
    let first = archive::archive_line(&issue).unwrap();
    resnapped.labels.push("one".to_string());
    let second = archive::archive_line(&resnapped).unwrap();
    resnapped.labels.push("two".to_string());
    let third = archive::archive_line(&resnapped).unwrap();
    let log = vault.issues_dir().join(".archive").join("closed.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, format!("{first}\n{second}\n{third}\n")).unwrap();
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: 1000\n",
    );

    // ONE fix run removes the keys AND compacts the dirty log.
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.hard_limit")),
        "the removal is reported: {repairs:?}"
    );
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("archive compact:") && row.contains("3 -> 1 lines")),
        "the same run compacts the area: {repairs:?}"
    );
    let compacted = fs::read_to_string(&log).unwrap();
    assert_eq!(compacted.lines().count(), 1, "{compacted}");

    // The second run is a real no-op: no repair, no byte change.
    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.is_empty(),
        "a second run repairs nothing: {repairs:?}"
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), compacted);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n",
    );
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "the archive area is healthy: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// cycle-3 class fix: parser-addressed removal, no out-of-block reach
// ---------------------------------------------------------------------------

/// The dedent/quote regression: a quoted retired key is removed from ITS
/// block, and a same-named key in a later block is never touched.
#[test]
fn doctor_fix_removes_only_the_retired_key_inside_its_block() {
    let vault = init_vault("retired-dedent-scope");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  \"hard_limit\": 1000\ngraph:\n  stale_policy: notify\n  hard_limit: 5\n",
    );
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.hard_limit")),
        "{repairs:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\ngraph:\n  stale_policy: notify\n  hard_limit: 5\n",
        "the quoted archive key goes; graph.hard_limit is untouched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_removes_a_single_quoted_retired_key() {
    let vault = init_vault("retired-single-quoted");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  'hard_limit': 1000\nindex:\n  auto: true\n",
    );
    archive_area_run(&vault, true, false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\nindex:\n  auto: true\n",
        "a single-quoted key is the same key"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_repairs_a_flow_mapping_retired_key() {
    let vault = init_vault("retired-flow");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive: {format: jsonl, hard_limit: 1000}\nindex:\n  auto: true\n",
    );
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.hard_limit")),
        "{repairs:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive: {format: jsonl}\nindex:\n  auto: true\n",
        "the flow collection stays well-formed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_keeps_a_file_header_above_a_removed_top_level_block() {
    let vault = init_vault("retired-file-header");
    let path = write_raw_config(
        &vault,
        "# nask.yaml header - must survive\narchive:\n  hard_limit: 1000\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\nindex:\n  auto: true\n",
    );
    archive_area_run(&vault, true, false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# nask.yaml header - must survive\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\nindex:\n  auto: true\n",
        "an indent-0 comment is a file header, not an attached key comment"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_dry_run_previews_the_removal_and_the_compaction() {
    let vault = init_vault("retired-dry-run-preview");
    let issue = issue::create_issue(&vault, "Dirty dry log", Some("body")).unwrap();
    let mut resnapped = issue.clone();
    let first = archive::archive_line(&issue).unwrap();
    resnapped.labels.push("one".to_string());
    let second = archive::archive_line(&resnapped).unwrap();
    resnapped.labels.push("two".to_string());
    let third = archive::archive_line(&resnapped).unwrap();
    let log = vault.issues_dir().join(".archive").join("closed.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, format!("{first}\n{second}\n{third}\n")).unwrap();
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: 1000\n",
    );
    let before_config = fs::read_to_string(&path).unwrap();
    let before_log = fs::read_to_string(&log).unwrap();

    // The dry run previews BOTH the removal and the compaction.
    let (_, planned) = archive_area_run(&vault, true, true);
    assert!(
        planned
            .iter()
            .any(|row| row.contains("would remove archive.hard_limit")),
        "{planned:?}"
    );
    assert!(
        planned.iter().any(|row| row.contains("would compact")),
        "the dry run previews the compaction the real run performs: {planned:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before_config);
    assert_eq!(fs::read_to_string(&log).unwrap(), before_log);

    // The real run does exactly what was previewed.
    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.hard_limit")),
        "{repairs:?}"
    );
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("archive compact:") && row.contains("3 -> 1 lines")),
        "{repairs:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_removes_a_retired_key_from_a_crlf_config() {
    let vault = init_vault("retired-crlf");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\r\nprefix: NASK\r\nstatus_fsm: false\r\narchive:\r\n  format: jsonl\r\n  hard_limit: 1000\r\nindex:\r\n  auto: true\r\n",
    );
    archive_area_run(&vault, true, false);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\r\nprefix: NASK\r\nstatus_fsm: false\r\narchive:\r\n  format: jsonl\r\nindex:\r\n  auto: true\r\n",
        "the key's own line goes; the remaining CRLF bytes are untouched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The CLASS invariant: for any input, the repair either leaves the file
/// byte-identical (a refusal) or writes a config that parses and carries no
/// retired key under `archive:`.
#[expect(
    clippy::too_many_lines,
    reason = "the corpus is the point: one line per input form the repair must cover"
)]
#[test]
fn doctor_fix_is_byte_identical_or_leaves_no_retired_key() {
    let cases: &[(&str, &str)] = &[
        (
            "unquoted scalar",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: 1000\nindex:\n  auto: true\n",
        ),
        (
            "double-quoted key",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  \"hard_limit\": 1000\nindex:\n  auto: true\n",
        ),
        (
            "single-quoted key",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  'hard_limit': 1000\nindex:\n  auto: true\n",
        ),
        (
            "quoted parent block",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\n\"archive\":\n  format: jsonl\n  hard_limit: 1000\nindex:\n  auto: true\n",
        ),
        (
            "flow mapping",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive: {format: jsonl, hard_limit: 1000}\nindex:\n  auto: true\n",
        ),
        (
            "anchor without alias",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: &hl 1000\nindex:\n  auto: true\n",
        ),
        (
            "anchor with dangling alias",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: &hl 1000\nref: *hl\n",
        ),
        (
            "retention block",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  retention:\n    max_lines: 500\nindex:\n  auto: true\n",
        ),
        (
            "comment between key and children",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  retention:\n    # note\n    max_lines: 500\nindex:\n  auto: true\n",
        ),
        (
            "null-valued retired key",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit:\nindex:\n  auto: true\n",
        ),
        (
            "flow sequence value",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: [1000]\nindex:\n  auto: true\n",
        ),
        (
            "block sequence value",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit:\n    - 1000\nindex:\n  auto: true\n",
        ),
        (
            "later same-named key",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  \"hard_limit\": 1000\ngraph:\n  stale_policy: notify\n  hard_limit: 5\n",
        ),
        (
            "attached nested comment",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  # retention note\n  retention:\n    max_lines: 5\nindex:\n  auto: true\n",
        ),
        (
            "trailing comment after block",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  retention:\n    max_lines: 5\n# trailing - survives\nindex:\n  auto: true\n",
        ),
        (
            "file header above whole block",
            "# header - survives\narchive:\n  hard_limit: 1000\nversion: \"1\"\nprefix: NASK\nstatus_fsm: false\nindex:\n  auto: true\n",
        ),
        (
            "duplicate key",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  hard_limit: 1\n  hard_limit: 2\n",
        ),
        (
            "tab indentation",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n\thard_limit: 1000\n",
        ),
        (
            "crlf line endings",
            "version: \"1\"\r\nprefix: NASK\r\nstatus_fsm: false\r\narchive:\r\n  format: jsonl\r\n  hard_limit: 1000\r\nindex:\r\n  auto: true\r\n",
        ),
        (
            "no final newline",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit: 1000",
        ),
    ];
    let vault = init_vault("retired-property");
    let path = vault.root.join(".nask").join("nask.yaml");
    let options = DoctorOptions {
        paths: &[],
        only: &[nask_core::doctor::DoctorArea::Archive],
        fix: true,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    for (label, before) in cases {
        fs::write(&path, before).unwrap();
        let _ = doctor_run(&vault, &options);
        let after = fs::read_to_string(&path).unwrap();
        if after == *before {
            continue;
        }
        let mapping: serde_yaml::Mapping = serde_yaml::from_str(&after).unwrap_or_else(|error| {
            panic!("{label}: a changed config must parse: {error}\n--- after ---\n{after}")
        });
        if let Some(archive) = mapping
            .get(serde_yaml::Value::String("archive".to_string()))
            .and_then(serde_yaml::Value::as_mapping)
        {
            for retired in ["hard_limit", "protected_statuses", "retention"] {
                assert!(
                    !archive.contains_key(serde_yaml::Value::String(retired.to_string())),
                    "{label}: a changed config must not keep {retired}\n--- after ---\n{after}"
                );
            }
        }
    }
    fs::remove_dir_all(&vault.root).ok();
}
