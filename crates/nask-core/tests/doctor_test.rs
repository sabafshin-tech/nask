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
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::archive;
use nask_core::doc;
use nask_core::doctor::{
    DoctorError, DoctorOptions, backfill_doc_sections, doctor_run, normalize_doc_skeleton,
};
use nask_core::issue::{self, IssueStatus};
use nask_core::parse;
use nask_core::subtask;
use nask_core::target::{TargetError, TargetKind, resolve_doc};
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

/// One string frontmatter field, or an empty string when absent.
fn fm_str(frontmatter: &serde_yaml::Mapping, key: &str) -> String {
    frontmatter
        .get(Value::String(key.to_string()))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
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
        .map_or_default(|event| event.lines.clone())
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

    let text = fs::read_to_string(vault.docs_dir().join("knowledge/foreign.md")).unwrap();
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
        .map_or_default(|event| event.lines.clone());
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
        .map_or_default(|event| event.lines.clone())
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

    // The dry run refuses the same removal instead of promising it.
    let (dry_rows, planned) = archive_area_run(&vault, true, true);
    assert!(
        planned
            .iter()
            .any(|row| row.contains("removing the retired keys") && row.contains("unparseable")),
        "the dry run carries the refusal reason: {planned:?}"
    );
    assert!(
        planned.iter().all(|row| !row.contains("would remove")),
        "the dry run promises no removal the real run refuses: {planned:?}"
    );
    assert!(
        dry_rows
            .iter()
            .any(|row| row.contains("archive.hard_limit") && row.contains("retired")),
        "the dry run still names every retired key: {dry_rows:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused dry run writes nothing"
    );
    assert!(
        !archive_area_healthy(&vault, true, true),
        "a refused plan leaves the dry-run projection unhealthy, as the real run does"
    );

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
    assert!(
        !archive_area_healthy(&vault, true, false),
        "the real run refuses the removal and reports the residual state unhealthy"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_removes_retired_keys_around_a_deeper_comment() {
    let vault = init_vault("retired-deeper-comment-overlap");
    let path = write_raw_config(
        &vault,
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit:\n    - 1000\n    # deeper note inside the sequence indentation\n  retention:\n    max_lines: 5\nindex:\n  auto: true\n",
    );
    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.hard_limit")),
        "{repairs:?}"
    );
    assert!(
        repairs
            .iter()
            .any(|row| row.contains("removed archive.retention")),
        "{repairs:?}"
    );
    assert!(
        rows.iter().all(|row| !row.contains("failed")),
        "the two removals do not refuse each other: {rows:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\nindex:\n  auto: true\n",
        "both retired keys and the comment between them go"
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
    let mut issue = issue::create_issue(&vault, "Dirty log", Some("body")).unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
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
            "deeper comment between retired keys",
            "version: \"1\"\nprefix: NASK\nstatus_fsm: false\narchive:\n  format: jsonl\n  hard_limit:\n    - 1000\n    # deeper note inside the sequence indentation\n  retention:\n    max_lines: 5\nindex:\n  auto: true\n",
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

// ---------------------------------------------------------------------------
// The archive repair: the total trigger and the report-only classes
// ---------------------------------------------------------------------------

/// One archive file's name, bytes, and mtime — the "did a repair write?"
/// shape. An unchanged vec means the repair changed no byte and bumped no
/// mtime.
type FileShape = Vec<(String, Vec<u8>, std::time::SystemTime)>;

fn archive_shape(vault: &Vault) -> FileShape {
    let dir = vault.issues_dir().join(".archive");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("closed"))
                && path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            (
                path.file_name().unwrap().to_string_lossy().to_string(),
                fs::read(&path).unwrap(),
                fs::metadata(&path).unwrap().modified().unwrap(),
            )
        })
        .collect()
}

fn archive_log_path(vault: &Vault, file: &str) -> PathBuf {
    vault.issues_dir().join(".archive").join(file)
}

fn write_closed_log(vault: &Vault, file: &str, lines: &[String]) {
    let path = archive_log_path(vault, file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(path, text).unwrap();
}

/// A closed issue in memory — the template every fixture line is built
/// from. The markdown it creates is irrelevant: the runs below select the
/// `archive` area only.
fn closed_template(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    let mut issue = issue::create_issue(vault, title, Some("body text")).unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    issue
}

/// A valid snapshot line of exactly `target_bytes` including its newline.
fn snapshot_line(template: &nask_core::issue::Issue, id: &str, target_bytes: u64) -> String {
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

/// Every effective archived id, sorted — the fold identity a repair must
/// not change.
fn closed_log_ids(vault: &Vault) -> Vec<String> {
    let mut ids: Vec<String> = archive::closed_effective_records(vault)
        .unwrap()
        .iter()
        .map(|issue| issue.id.clone())
        .collect();
    ids.sort();
    ids
}

/// The over-bound fixture: six 1,200-byte records (7,200 B) against the
/// 4,096-byte floor bound.
fn over_bound_log(vault: &Vault) {
    let template = closed_template(vault, "Over-bound template");
    let lines: Vec<String> = (0..6)
        .map(|index| snapshot_line(&template, &format!("NASK-{index:06}"), 1200))
        .collect();
    write_closed_log(vault, "closed.jsonl", &lines);
}

#[test]
fn doctor_reports_an_over_bound_log() {
    let vault = init_vault("over-bound-report");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    over_bound_log(&vault);

    let (rows, repairs) = archive_area_run(&vault, false, false);
    assert!(repairs.is_empty(), "a report writes nothing: {repairs:?}");
    let bound_rows: Vec<&String> = rows
        .iter()
        .filter(|row| row.contains("archive.segment.max_bytes"))
        .collect();
    assert_eq!(
        bound_rows.len(),
        1,
        "the over-bound fact is one row, not a finding row plus a term row: {rows:?}"
    );
    assert!(
        bound_rows[0].contains("7200"),
        "the row carries the measured size: {bound_rows:?}"
    );
    assert!(
        bound_rows[0].contains("nask vault doctor fix --only archive"),
        "the row names the repair: {bound_rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_seals_an_over_bound_log() {
    let vault = init_vault("over-bound-fix");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    over_bound_log(&vault);
    let before_ids = closed_log_ids(&vault);
    let before_total: u64 = archive_shape(&vault)
        .iter()
        .map(|(_, bytes, _)| u64::try_from(bytes.len()).unwrap())
        .sum();
    assert_eq!(before_total, 7200);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.iter().any(|row| row.contains("archive seal:")),
        "the repair reports the seal: {repairs:?}"
    );
    let shape = archive_shape(&vault);
    assert_eq!(shape.len(), 2, "one segment plus the current: {shape:?}");
    for (name, bytes, _) in &shape {
        assert!(
            u64::try_from(bytes.len()).unwrap() <= 4096,
            "{name} is over the bound"
        );
    }
    let after_total: u64 = shape
        .iter()
        .map(|(_, bytes, _)| u64::try_from(bytes.len()).unwrap())
        .sum();
    assert_eq!(
        after_total, before_total,
        "the seal preserves the byte total"
    );
    assert_eq!(
        closed_log_ids(&vault),
        before_ids,
        "every archived id still resolves"
    );
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "the post-repair report is clean: {rows:?}"
    );

    let after = archive_shape(&vault);
    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert_eq!(archive_shape(&vault), after, "a second run writes no byte");
    assert!(
        repairs.is_empty(),
        "a second run repairs nothing: {repairs:?}"
    );
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "{rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_dry_run_plans_the_seal_and_writes_nothing() {
    let vault = init_vault("over-bound-dry-run");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    over_bound_log(&vault);
    let before = archive_shape(&vault);

    let (_, planned) = archive_area_run(&vault, true, true);
    assert_eq!(
        archive_shape(&vault),
        before,
        "a dry run writes no byte and bumps no mtime"
    );
    let plan_row = planned
        .iter()
        .find(|row| row.contains("would seal"))
        .unwrap_or_else(|| panic!("the plan states the seal: {planned:?}"));

    let (_, repairs) = archive_area_run(&vault, true, false);
    let segment = archive_shape(&vault)
        .into_iter()
        .map(|(name, _, _)| name)
        .find(|name| name != "closed.jsonl")
        .expect("the real run creates the segment");
    assert!(
        plan_row.contains(&segment),
        "the plan names the segment the real run creates ({segment}): {plan_row}"
    );
    assert_eq!(
        repairs.len(),
        1,
        "the real run performs the one planned repair: {repairs:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The facts one doctor seal row states: the segment names it would
/// create, and the lines it would leave in the current file.
fn planned_seal(row: &str) -> (Vec<String>, usize) {
    let (_, after) = row
        .split_once("segment(s) (")
        .unwrap_or_else(|| panic!("a seal row names its segments: {row}"));
    let (names, rest) = after
        .split_once(") and keep ")
        .unwrap_or_else(|| panic!("a seal row names its remainder: {row}"));
    let names = names.split(", ").map(str::to_string).collect();
    let (lines, _) = rest
        .split_once(" line(s)")
        .unwrap_or_else(|| panic!("a seal row counts its remainder lines: {row}"));
    (names, lines.parse().unwrap())
}

/// The archived closed-log files, current last: `(name, bytes)`.
fn archive_files(vault: &Vault) -> Vec<(String, Vec<u8>)> {
    archive_shape(vault)
        .into_iter()
        .map(|(name, bytes, _)| (name, bytes))
        .collect()
}

/// The names of the segments in the archive directory.
fn archive_segments(vault: &Vault) -> Vec<String> {
    archive_files(vault)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "closed.jsonl")
        .collect()
}

/// Whether the archive area's run reports its residual state healthy.
fn archive_area_healthy(vault: &Vault, fix: bool, dry_run: bool) -> bool {
    let options = DoctorOptions {
        paths: &[],
        only: &[nask_core::doctor::DoctorArea::Archive],
        fix,
        dry_run,
        skeleton_only: false,
        annotations: &[],
    };
    doctor_run(vault, &options).unwrap().healthy
}

#[test]
fn doctor_plan_matches_the_run_when_compaction_changes_the_seal() {
    let vault = init_vault("plan-after-chop");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = closed_template(&vault, "Post-chop template");
    // Nine 1,000-byte snapshots; line 2 re-snapshots line 1's id, so the
    // chop drops one line. The eight survivors pack tighter than nine: one
    // segment and a four-line remainder, not two segments and one line.
    let mut lines = vec![
        snapshot_line(&template, "NASK-pcAA01", 1000),
        snapshot_line(&template, "NASK-pcAA01", 1000),
    ];
    for index in 1..=7 {
        lines.push(snapshot_line(
            &template,
            &format!("NASK-pcB{index:03}"),
            1000,
        ));
    }
    write_closed_log(&vault, "closed.jsonl", &lines);

    let (_, planned) = archive_area_run(&vault, true, true);
    assert!(
        planned
            .iter()
            .any(|row| row.contains("would compact") && row.contains("9 -> 8")),
        "the plan states the compaction the run performs: {planned:?}"
    );
    let seal_rows: Vec<&String> = planned
        .iter()
        .filter(|row| row.starts_with("archive seal:"))
        .collect();
    assert_eq!(seal_rows.len(), 1, "one seal plan: {planned:?}");
    let (planned_names, planned_remainder) = planned_seal(seal_rows[0]);
    assert_eq!(
        planned_names.len(),
        1,
        "the chop leaves eight lines, which seal into one segment: {planned:?}"
    );
    assert_eq!(
        planned_remainder, 4,
        "the plan keeps the post-chop remainder: {planned:?}"
    );

    let (_, repairs) = archive_area_run(&vault, true, false);
    let segments = archive_segments(&vault);
    assert_eq!(
        segments, planned_names,
        "the plan names the segments the run creates: {repairs:?}"
    );
    let current = archive_files(&vault)
        .into_iter()
        .find(|(name, _)| name == "closed.jsonl")
        .expect("the current file remains")
        .1;
    assert_eq!(
        String::from_utf8_lossy(&current).lines().count(),
        planned_remainder,
        "the plan states the lines the run keeps: {repairs:?}"
    );
    assert!(
        repairs
            .iter()
            .any(|row| row.starts_with("archive seal:") && row.contains(&segments[0])),
        "the run reports the planned seal: {repairs:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_plan_skips_the_seal_the_run_skips_after_compaction() {
    let vault = init_vault("plan-skip-seal");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = closed_template(&vault, "Skip template");
    // Six 1,200-byte snapshots of three ids (7,200 B): the chop keeps one
    // snapshot per id (3,600 B), which is under the bound, so the seal has
    // nothing to do.
    let mut lines = Vec::new();
    for id in ["NASK-sk0001", "NASK-sk0002", "NASK-sk0003"] {
        lines.push(snapshot_line(&template, id, 1200));
        lines.push(snapshot_line(&template, id, 1200));
    }
    write_closed_log(&vault, "closed.jsonl", &lines);

    let (_, planned) = archive_area_run(&vault, true, true);
    assert!(
        planned
            .iter()
            .any(|row| row.contains("would compact") && row.contains("6 -> 3")),
        "the plan states the compaction the run performs: {planned:?}"
    );
    assert!(
        planned.iter().all(|row| !row.starts_with("archive seal:")),
        "the post-chop file is under the bound, so the plan names no seal: {planned:?}"
    );

    let (_, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.iter().all(|row| !row.starts_with("archive seal:")),
        "the run seals nothing: {repairs:?}"
    );
    assert!(archive_segments(&vault).is_empty(), "no segment is created");
    let current = archive_files(&vault)
        .into_iter()
        .find(|(name, _)| name == "closed.jsonl")
        .expect("the current file remains")
        .1;
    assert_eq!(
        String::from_utf8_lossy(&current).lines().count(),
        3,
        "the run keeps the three retained snapshots"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_over_bound_row_names_the_remainder_when_a_record_cannot_fit() {
    let vault = init_vault("over-bound-remainder");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = closed_template(&vault, "Remainder template");
    // 1,000 + 1,000 + 5,000 B at 4,096: the seal packs the two small
    // records and leaves the oversized one. The row must say the remainder
    // still breaches, not that nothing can be sealed.
    let lines = vec![
        snapshot_line(&template, "NASK-rm0001", 1000),
        snapshot_line(&template, "NASK-rm0002", 1000),
        snapshot_line(&template, "NASK-rm0003", 5000),
    ];
    write_closed_log(&vault, "closed.jsonl", &lines);

    let (rows, planned) = archive_area_run(&vault, true, true);
    let row = rows
        .iter()
        .find(|row| row.contains("to seal it into ordered segments"))
        .unwrap_or_else(|| panic!("the over-bound row is reported: {rows:?}"));
    assert!(
        !row.contains("nothing can be sealed"),
        "the seal reclaims the packable lines, so the row must not deny it: {row}"
    );
    assert!(
        row.contains("remainder"),
        "the row names the remainder that still breaches the bound: {row}"
    );
    assert!(
        planned
            .iter()
            .any(|row| row.starts_with("archive seal:") && row.contains("keep 1 line(s)")),
        "the plan states the seal the run performs: {planned:?}"
    );
    assert!(
        !archive_area_healthy(&vault, true, true),
        "a record larger than the bound is not projected healthy"
    );

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs
            .iter()
            .any(|row| row.starts_with("archive seal:") && row.contains("2 line(s)")),
        "the run seals the two packable lines: {repairs:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("record is 5000 bytes")),
        "the oversized record is still named after the seal: {rows:?}"
    );
    assert!(
        rows.iter()
            .all(|row| !row.contains("to seal it into ordered segments")),
        "the file now holds only the indivisible record, so no file-level row remains: {rows:?}"
    );
    assert!(
        !archive_area_healthy(&vault, true, false),
        "the run cannot clear an indivisible record"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_dry_run_projection_is_honest_about_a_permanent_dirty_ratio() {
    let vault = init_vault("ratio-permanent");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Ratio template");
    // One snapshot and three retained deltas: ratio 0.750. The chop keeps
    // every line (the deltas fold onto the last snapshot), so compaction
    // cannot bring the set under the 0.5 threshold.
    let lines = vec![
        snapshot_line(&template, "NASK-rp0001", 600),
        comment_delta("NASK-rp0001", "2026-08-05T01:00:00Z"),
        comment_delta("NASK-rp0001", "2026-08-05T02:00:00Z"),
        comment_delta("NASK-rp0001", "2026-08-05T03:00:00Z"),
    ];
    write_closed_log(&vault, "closed.jsonl", &lines);
    let before = archive_shape(&vault);

    let (rows, planned) = archive_area_run(&vault, true, true);
    assert!(
        rows.iter().any(|row| row.contains("dirty ratio 0.750")),
        "the ratio row is reported: {rows:?}"
    );
    assert!(
        planned.iter().all(|row| !row.contains("would compact")),
        "the chop drops no line: {planned:?}"
    );
    assert!(
        !archive_area_healthy(&vault, true, true),
        "the dry run must not project a health the run cannot reach"
    );

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(repairs.is_empty(), "no repair runs: {repairs:?}");
    assert!(
        rows.iter().any(|row| row.contains("dirty ratio 0.750")),
        "the ratio row survives the repair: {rows:?}"
    );
    assert!(
        !archive_area_healthy(&vault, true, false),
        "the run leaves the permanent ratio in place"
    );
    assert_eq!(
        archive_shape(&vault),
        before,
        "a log with nothing to reclaim is left untouched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_dry_run_projects_a_ratio_the_compaction_clears() {
    let vault = init_vault("ratio-clearable");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Clearable ratio template");
    // Three files, six snapshots, two ids: the last snapshot per id is in
    // the current file, so the four earlier ones are superseded and the
    // chop clears the ratio (0.667 -> 0.0).
    for file in [
        "closed-2026-09-001.jsonl",
        "closed-2026-10-001.jsonl",
        "closed.jsonl",
    ] {
        write_closed_log(
            &vault,
            file,
            &[
                snapshot_line(&template, "NASK-cl0001", 600),
                snapshot_line(&template, "NASK-cl0002", 600),
            ],
        );
    }
    let before = archive_shape(&vault);

    let (rows, planned) = archive_area_run(&vault, true, true);
    let row = rows
        .iter()
        .find(|row| row.contains("dirty ratio"))
        .unwrap_or_else(|| panic!("the ratio row is reported: {rows:?}"));
    assert!(
        row.contains("dirty ratio 0.667"),
        "the set ratio counts the four superseded snapshots: {row}"
    );
    assert!(
        row.contains("run nask vault doctor fix to compact"),
        "a clearable ratio keeps the repair route: {row}"
    );
    assert!(
        !row.contains("cannot clear"),
        "the permanence clause belongs to a ratio the chop cannot clear: {row}"
    );
    assert!(
        planned.iter().any(|row| row.contains("would compact")),
        "the plan names the compaction: {planned:?}"
    );
    assert!(
        archive_area_healthy(&vault, true, true),
        "the dry run projects the health the repair reaches (the exit-code driver)"
    );
    assert_eq!(archive_shape(&vault), before, "a dry run writes no byte");

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.iter().any(|row| row.contains("archive compact:")),
        "the run performs the compaction: {repairs:?}"
    );
    assert!(
        archive_area_healthy(&vault, true, false),
        "the run clears the ratio (exit 0): {rows:?}"
    );
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "the post-repair report is clean: {rows:?}"
    );
    assert!(
        rows.iter().all(|row| !row.contains("dirty ratio")),
        "the ratio row is gone: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_leaves_a_clean_under_bound_log_byte_identical() {
    let vault = init_vault("clean-under-bound");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Clean template");
    let lines: Vec<String> = (0..5)
        .map(|index| snapshot_line(&template, &format!("NASK-{index:06}"), 1200))
        .collect();
    write_closed_log(&vault, "closed.jsonl", &lines);
    let before = archive_shape(&vault);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert_eq!(
        archive_shape(&vault),
        before,
        "a clean under-bound log is not touched"
    );
    assert!(repairs.is_empty(), "{repairs:?}");
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "{rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_compacts_when_superseded_records_exist_even_at_a_low_dirty_ratio() {
    let vault = init_vault("superseded-low-ratio");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Superseded template");
    // One superseded snapshot among six lines: the set ratio is 1/6, far
    // below the 0.5 threshold, and the fold already skips that line.
    let ids = ["NASK-u0000A", "NASK-u0000A", "NASK-u0000B"];
    let mut lines: Vec<String> = ids
        .iter()
        .map(|id| snapshot_line(&template, id, 600))
        .collect();
    for id in ["NASK-u0000C", "NASK-u0000D", "NASK-u0000E"] {
        lines.push(snapshot_line(&template, id, 600));
    }
    write_closed_log(&vault, "closed.jsonl", &lines);
    let before_ids = closed_log_ids(&vault);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.iter().any(|row| row.contains("archive compact:")),
        "the reclaim term fires the compaction: {repairs:?}"
    );
    assert!(
        repairs.iter().all(|row| !row.contains("archive seal:")),
        "the log is under the bound, so no seal runs: {repairs:?}"
    );
    assert_eq!(
        closed_log_ids(&vault),
        before_ids,
        "compaction keeps every effective record"
    );
    let total_lines: usize = archive_shape(&vault)
        .iter()
        .map(|(_, bytes, _)| String::from_utf8_lossy(bytes).lines().count())
        .sum();
    assert_eq!(total_lines, 5, "the superseded snapshot is reclaimed");
    assert!(
        rows.iter().all(|row| !row.contains("dirty ratio")),
        "the ratio never exceeded the threshold: {rows:?}"
    );
    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.is_empty(),
        "a second run repairs nothing: {repairs:?}"
    );
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "{rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_compacts_when_a_finding_names_a_droppable_line() {
    let vault = init_vault("finding-droppable");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Droppable template");
    // A delta that precedes its id's first snapshot: the fold skips it,
    // doctor flags it, and the chop drops it. The ratio alone (1/5) is
    // under the threshold, so only the structural term can send the log
    // through the chop.
    let mut lines = vec![comment_delta("NASK-orpha1", "2026-11-01T00:00:00Z")];
    for (index, id) in ["NASK-orpha1", "NASK-b00001", "NASK-b00002", "NASK-b00003"]
        .iter()
        .enumerate()
    {
        lines.push(snapshot_line(
            &template,
            id,
            1200 + u64::try_from(index).unwrap(),
        ));
    }
    write_closed_log(&vault, "closed.jsonl", &lines);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        rows.iter().all(|row| row.contains("archive: ok")),
        "the repairable finding clears in the same run: {rows:?}"
    );
    assert!(
        repairs.iter().any(|row| row.contains("archive compact:")),
        "the structural term fires the compaction: {repairs:?}"
    );
    let total_lines: usize = archive_shape(&vault)
        .iter()
        .map(|(_, bytes, _)| String::from_utf8_lossy(bytes).lines().count())
        .sum();
    assert_eq!(total_lines, 4, "the fold-invisible delta is dropped");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_leaves_a_report_only_finding() {
    let vault = init_vault("report-only-file");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Report-only file template");
    // A name matching `closed*.jsonl` that is neither the current log nor a
    // segment has no fold position: it is never read, and no repair may
    // touch it.
    write_closed_log(
        &vault,
        "closed-typo.jsonl",
        &[snapshot_line(&template, "NASK-typ000", 600)],
    );
    let before = archive_shape(&vault);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        rows.iter()
            .any(|row| row.contains("closed-typo.jsonl") && row.contains("unexpected")),
        "the stray file is reported: {rows:?}"
    );
    assert!(repairs.is_empty(), "no repair touches it: {repairs:?}");
    assert_eq!(archive_shape(&vault), before, "the file is left in place");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_reports_a_corrupt_archive_line() {
    let vault = init_vault("corrupt-line");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    // The line cannot parse as an issue record: doctor reports it, and the
    // repair refuses to rewrite the log rather than laundering the line.
    write_closed_log(
        &vault,
        "closed.jsonl",
        &["{\"kind\":\"snapshot\"}".to_string()],
    );
    let before = archive_shape(&vault);

    let (rows, _) = archive_area_run(&vault, false, false);
    assert!(
        rows.iter().any(|row| row.contains("closed.jsonl:1:")),
        "the corrupt line is a reportable finding: {rows:?}"
    );
    let (rows, _) = archive_area_run(&vault, true, false);
    assert!(
        rows.iter().any(|row| row.contains("closed.jsonl:1:")),
        "the finding survives the repair: {rows:?}"
    );
    assert_eq!(archive_shape(&vault), before, "the log is not rewritten");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_compaction_needs_the_set_ratio_not_one_segment() {
    let vault = init_vault("set-ratio-no-trigger");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = closed_template(&vault, "Set ratio template");
    write_closed_log(
        &vault,
        "closed-2026-10-001.jsonl",
        &[
            snapshot_line(&template, "NASK-s0000A", 600),
            snapshot_line(&template, "NASK-s0000B", 600),
        ],
    );
    write_closed_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[comment_delta("NASK-s0000A", "2026-11-02T00:00:00Z")],
    );
    write_closed_log(
        &vault,
        "closed.jsonl",
        &[
            snapshot_line(&template, "NASK-s0000C", 600),
            snapshot_line(&template, "NASK-s0000D", 600),
        ],
    );
    let before = archive_shape(&vault);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert_eq!(
        archive_shape(&vault),
        before,
        "a delta-only segment does not trigger compaction on its own"
    );
    assert!(repairs.is_empty(), "{repairs:?}");
    assert!(
        rows.iter().all(|row| !row.contains("dirty ratio")),
        "the per-segment 1.000 is not reported: {rows:?}"
    );
    let (rows, _) = archive_area_run(&vault, false, false);
    assert!(
        rows.iter().all(|row| !row.contains("dirty ratio")),
        "the report uses the same set ratio: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_compacts_a_log_whose_set_ratio_exceeds_the_threshold() {
    let vault = init_vault("set-ratio-trigger");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = closed_template(&vault, "Set trigger template");
    let line = |id: &str| snapshot_line(&template, id, 600);
    write_closed_log(
        &vault,
        "closed-2026-10-001.jsonl",
        &[line("NASK-t0000A"), line("NASK-t0000B")],
    );
    write_closed_log(
        &vault,
        "closed-2026-11-001.jsonl",
        &[line("NASK-t0000A"), line("NASK-t0000B")],
    );
    write_closed_log(
        &vault,
        "closed.jsonl",
        &[line("NASK-t0000A"), line("NASK-t0000B")],
    );
    let before_ids = closed_log_ids(&vault);

    let (rows, repairs) = archive_area_run(&vault, true, false);
    assert!(
        repairs.iter().any(|row| row.contains("archive compact:")),
        "the set ratio fires the compaction: {repairs:?}"
    );
    assert_eq!(
        closed_log_ids(&vault),
        before_ids,
        "compaction keeps every effective record"
    );
    let total_lines: usize = archive_shape(&vault)
        .iter()
        .map(|(_, bytes, _)| String::from_utf8_lossy(bytes).lines().count())
        .sum();
    assert_eq!(total_lines, 2, "the superseded snapshots are reclaimed");
    assert!(
        rows.iter().all(|row| !row.contains("dirty ratio")),
        "the ratio clears in the same run: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_skips_unchanged_segments() {
    let vault = init_vault("skip-unchanged");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 4096");
    let template = closed_template(&vault, "Skip template");
    // The segment holds its id's only snapshot plus three deltas after it:
    // nothing a chop would remove, so the file must not be rewritten.
    write_closed_log(
        &vault,
        "closed-2026-10-001.jsonl",
        &[
            snapshot_line(&template, "NASK-k0000B", 600),
            comment_delta("NASK-k0000B", "2026-10-02T00:00:00Z"),
            comment_delta("NASK-k0000B", "2026-10-03T00:00:00Z"),
            comment_delta("NASK-k0000B", "2026-10-04T00:00:00Z"),
        ],
    );
    // The current holds a superseded snapshot: the set ratio is 4/6 and
    // the chop removes exactly that line.
    write_closed_log(
        &vault,
        "closed.jsonl",
        &[
            snapshot_line(&template, "NASK-k0000A", 600),
            snapshot_line(&template, "NASK-k0000A", 601),
        ],
    );
    let before = archive_shape(&vault);
    let segment_before = before
        .iter()
        .find(|(name, _, _)| name != "closed.jsonl")
        .cloned()
        .expect("the fixture segment exists");

    let (_, repairs) = archive_area_run(&vault, true, false);
    let after = archive_shape(&vault);
    let segment_after = after
        .iter()
        .find(|(name, _, _)| name != "closed.jsonl")
        .cloned()
        .expect("the fixture segment still exists");
    assert_eq!(
        segment_after, segment_before,
        "the unchanged segment is not rewritten (bytes and mtime stable)"
    );
    let current_after = after
        .iter()
        .find(|(name, _, _)| name == "closed.jsonl")
        .expect("the current file exists");
    assert_eq!(
        String::from_utf8_lossy(&current_after.1).lines().count(),
        1,
        "the current loses exactly the superseded snapshot: {current_after:?}"
    );
    assert_eq!(
        repairs
            .iter()
            .filter(|row| row.contains("archive compact:"))
            .count(),
        1,
        "only the rewritten file is reported: {repairs:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_reports_the_eviction_residue() {
    let vault = init_vault("archive-residue");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let mut issue = issue::create_issue(&vault, "Residue", Some("body text")).unwrap();
    issue.status = IssueStatus::InProgress;
    let line = archive::archive_line(&issue).unwrap();
    write_closed_log(&vault, "closed.jsonl", std::slice::from_ref(&line));

    let (rows, _) = archive_area_run(&vault, false, false);
    assert!(
        rows.iter()
            .any(|row| row.contains("historical residue")
                && row.contains("nask vault archive hydrate")),
        "residue is reported with its recovery path: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The full-catalogue doctor options.
const fn full_options(fix: bool, dry_run: bool) -> DoctorOptions<'static> {
    DoctorOptions {
        paths: &[],
        only: &[],
        fix,
        dry_run,
        skeleton_only: false,
        annotations: &[],
    }
}

/// The state a pre-fix generator could write: a live issue and a document
/// whose frontmatter id is that issue's id.
///
/// The document is created by the product FIRST and only its id is then
/// replaced, so it is otherwise complete: the collision check is the only
/// repair a fix run has to make on it (and a test that watches the write
/// sees that repair alone).
fn seed_issue_id_collision(vault: &Vault) -> issue::Issue {
    let issue = issue::create_issue(vault, "Colliding issue", None).unwrap();
    let created = doc::create_doc(vault, "doc", "Collides", None).unwrap();
    let text = fs::read_to_string(&created.path).unwrap();
    let collided = parse::set_frontmatter_key(&text, "id", issue.id.clone()).unwrap();
    fs::write(&created.path, collided).unwrap();
    issue
}

/// A vault written before the id generator read issue ids can hold a
/// document whose frontmatter id is a live issue's id. Doctor flags the
/// collision and re-generates the DOCUMENT's id: the issue id is the
/// tracker's primary key and never moves, and the document keeps its type
/// and its body.
#[test]
fn doctor_flags_and_repairs_a_document_sharing_an_issue_id() {
    let vault = init_vault("id-collision");
    let issue = seed_issue_id_collision(&vault);
    let doc_path = vault.docs_dir().join("knowledge/collides.md");
    let before = fs::read_to_string(&doc_path).unwrap();
    let options = full_options;

    // Diagnose: the collision is named, with both the file and the id.
    let diagnose = doctor_run(&vault, &options(false, false)).unwrap();
    let check = diagnose
        .events
        .iter()
        .find(|event| event.id == "id-collisions")
        .expect("the collision check always reports");
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: false, .. }
        ),
        "a collision is a finding: {check:?}"
    );
    assert!(
        check.lines.iter().any(|row| row.contains("[ID-COLLISION]")
            && row.contains("collides.md")
            && row.contains(&issue.id)),
        "the finding names the file and the id: {:?}",
        check.lines
    );

    // Dry run: the plan is reported, nothing is written.
    let planned = doctor_run(&vault, &options(true, true)).unwrap();
    assert!(
        planned
            .events
            .iter()
            .any(|event| event.lines.iter().any(|line| {
                line.contains("would re-generate") && line.contains("collides.md")
            })),
        "the dry run plans the re-generation"
    );
    assert!(
        fs::read_to_string(&doc_path).unwrap().contains(&issue.id),
        "a dry run must not rewrite the document"
    );

    // Fix: the document's id is re-generated and reported.
    let fixed = doctor_run(&vault, &options(true, false)).unwrap();
    let repairs: Vec<String> = fixed
        .events
        .iter()
        .filter(|event| event.id == "hygiene")
        .flat_map(|event| event.lines.clone())
        .collect();
    assert!(
        repairs
            .iter()
            .any(|line| line.contains("re-generated") && line.contains(&issue.id)),
        "the repair names the old id: {repairs:?}"
    );

    let text = fs::read_to_string(&doc_path).unwrap();
    let document = parse::Document::parse(&text).unwrap();
    let frontmatter = document.frontmatter.as_ref().expect("frontmatter present");
    let fresh = frontmatter
        .get(Value::String("id".to_string()))
        .and_then(Value::as_str)
        .expect("the document still carries an id");
    assert_ne!(fresh, issue.id, "the collision is gone");
    assert!(
        fresh.strip_prefix("NASK-").is_some_and(|suffix| {
            suffix.len() == 6
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        }),
        "the fresh id has the vault contract shape: {fresh:?}"
    );
    assert_eq!(
        frontmatter
            .get(Value::String("type".to_string()))
            .and_then(Value::as_str),
        Some("doc"),
        "the document's type survives the repair"
    );
    assert_eq!(
        text,
        before.replace(&issue.id, fresh),
        "the repair changes the id and nothing else"
    );

    // The issue is untouched, and a second diagnose is clean.
    let issue_path = issue::issue_path_for(&vault, None, issue.status, &issue.id, &issue.slug);
    assert!(issue_path.is_file(), "the issue must survive the repair");
    let after = doctor_run(&vault, &options(false, false)).unwrap();
    let check = after
        .events
        .iter()
        .find(|event| event.id == "id-collisions")
        .unwrap();
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: true, .. }
        ),
        "the collision is gone after the repair: {check:?}"
    );
}

/// Two live issue files claiming one id are flagged (report-only: the
/// repair is a cross-reference migration, not a frontmatter edit).
#[test]
fn doctor_flags_two_live_issues_sharing_an_id() {
    let vault = init_vault("issue-id-duplicate");
    let first = issue::create_issue(&vault, "First", None).unwrap();
    let second = issue::create_issue(&vault, "Second", None).unwrap();
    // Hand-craft the duplicate: a copy of the second issue's file carrying
    // the first issue's id, which no writer would produce.
    let second_path = issue::issue_path_for(&vault, None, second.status, &second.id, &second.slug);
    let text = fs::read_to_string(&second_path).unwrap();
    let duplicated = text.replace(&second.id, &first.id);
    let duplicate_path = second_path
        .parent()
        .unwrap()
        .join(format!("{}-duplicate-of-first.md", first.id));
    fs::write(&duplicate_path, duplicated).unwrap();

    let options = DoctorOptions {
        paths: &[],
        only: &[],
        fix: false,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    let run = doctor_run(&vault, &options).unwrap();
    let check = run
        .events
        .iter()
        .find(|event| event.id == "issue-id-duplicates")
        .expect("the duplicate check always reports");
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "a duplicate issue id is a report-only finding: {check:?}"
    );
    assert!(
        check.lines.iter().any(|row| row.contains("[ID-DUPLICATE]")
            && row.contains(&first.id)
            && row.contains("duplicate-of-first")),
        "the finding names both files: {:?}",
        check.lines
    );
}

/// Two documents claiming one LIVE issue id are both re-minted by the
/// collision repair, and one fix run must end healthy: the id this run
/// removed cannot still be reported as a document duplicate, or a clean
/// vault would fail its own repair run.
#[test]
fn doctor_fix_of_two_documents_sharing_an_issue_id_ends_healthy() {
    let vault = init_vault("doc-issue-id-duplicate");
    // Settle the scaffold first, so the only findings in the measured run
    // are the seeded collision and whatever it repairs.
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::create_dir_all(vault.issues_dir()).unwrap();
    doctor_run(&vault, &full_options(true, false)).unwrap();

    let issue = issue::create_issue(&vault, "Colliding issue", None).unwrap();
    for title in ["First claimant", "Second claimant"] {
        let created = doc::create_doc(&vault, "doc", title, None).unwrap();
        let text = fs::read_to_string(&created.path).unwrap();
        let collided = parse::set_frontmatter_key(&text, "id", issue.id.as_str()).unwrap();
        fs::write(&created.path, collided).unwrap();
    }
    nask_core::index::build(&vault).unwrap();

    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(
        fixed.healthy,
        "one fix run must leave the vault clean: {:?}",
        fixed.events
    );
    let duplicates = fixed
        .events
        .iter()
        .find(|event| event.id == "doc-id-duplicates")
        .expect("the duplicate check always reports");
    assert!(
        matches!(
            duplicates.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: true, .. }
        ),
        "the repaired id is not a duplicate: {duplicates:?}"
    );
    assert!(
        !duplicates
            .lines
            .iter()
            .any(|line| line.contains("[ID-DUPLICATE]")),
        "no duplicate row for the id the run removed: {:?}",
        duplicates.lines
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A document whose non-contract id equals a non-contract issue
/// frontmatter id is repaired once: the collision repair owns the id, so
/// the format check cannot re-mint the same file again and print a second
/// line naming an id the file no longer holds.
#[test]
fn doctor_fix_repairs_a_non_contract_collision_once() {
    let vault = init_vault("doc-issue-noncontract");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::create_dir_all(vault.issues_dir()).unwrap();
    doctor_run(&vault, &full_options(true, false)).unwrap();

    // A hand-edited issue carrying a non-contract id, and a document with
    // the same id: the collision repair is the one that runs first.
    let issue = issue::create_issue(&vault, "Hand id issue", None).unwrap();
    let issue_path = issue::issue_path_for(&vault, None, issue.status, &issue.id, &issue.slug);
    let issue_text = fs::read_to_string(&issue_path).unwrap();
    let hand_edited = parse::set_frontmatter_key(&issue_text, "id", "alpha-note").unwrap();
    fs::write(&issue_path, &hand_edited).unwrap();
    let created = doc::create_doc(&vault, "doc", "Colliding doc", None).unwrap();
    let text = fs::read_to_string(&created.path).unwrap();
    let collided = parse::set_frontmatter_key(&text, "id", "alpha-note").unwrap();
    fs::write(&created.path, collided).unwrap();
    nask_core::index::build(&vault).unwrap();

    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    let repairs: Vec<&str> = fixed
        .events
        .iter()
        .flat_map(|event| event.lines.iter())
        .filter(|line| line.contains("re-generated") && line.contains("colliding-doc.md"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        repairs.len(),
        1,
        "one repair, one file, one line: {repairs:?}"
    );
    assert!(repairs[0].contains("alpha-note"), "{repairs:?}");

    let after = fs::read_to_string(&created.path).unwrap();
    let parsed = parse::Document::parse(&after).unwrap();
    let frontmatter = parsed.frontmatter.as_ref().expect("frontmatter present");
    let fresh = fm_str(frontmatter, "id");
    assert!(
        fresh.strip_prefix("NASK-").is_some_and(|suffix| {
            suffix.len() == 6
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        }),
        "the document holds a contract id after the run: {fresh:?}"
    );
    assert!(
        repairs[0].contains(&fresh),
        "the repair line names the id the file holds: {repairs:?}"
    );

    // The issue side never moves, contract-shaped or not.
    let issue_after = parse::Document::parse(&fs::read_to_string(&issue_path).unwrap()).unwrap();
    assert_eq!(
        fm_str(
            issue_after
                .frontmatter
                .as_ref()
                .expect("frontmatter present"),
            "id"
        ),
        "alpha-note",
        "the issue keeps its id"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A live issue whose file stem does not address the id it carries: the
/// file was renamed by hand, or its frontmatter id was hand-edited. The
/// resolver reaches an issue by its stem (`<id>` or `<id>-<slug>`), so
/// either state leaves the id, or the address the user believes the issue
/// holds, unreachable — and nothing else reports it. The finding names the
/// file, the id and the stem, and a fix run moves neither address.
#[test]
fn doctor_reports_an_issue_id_that_its_stem_does_not_address() {
    let vault = init_vault("issue-id-address");
    fs::create_dir_all(vault.issues_dir()).unwrap();
    doctor_run(&vault, &full_options(true, false)).unwrap();

    let renamed = issue::create_issue(&vault, "Renamed by hand", None).unwrap();
    let renamed_path =
        issue::issue_path_for(&vault, None, renamed.status, &renamed.id, &renamed.slug);
    let hand_stem = renamed_path.with_file_name("renamed-by-hand.md");
    fs::rename(&renamed_path, &hand_stem).unwrap();

    let edited = issue::create_issue(&vault, "Edited id", None).unwrap();
    let edited_path = issue::issue_path_for(&vault, None, edited.status, &edited.id, &edited.slug);
    let edited_stem = edited_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap()
        .to_string();
    let edited_text = parse::set_frontmatter_key(
        &fs::read_to_string(&edited_path).unwrap(),
        "id",
        "NASK-zzzzzz",
    )
    .unwrap();
    fs::write(&edited_path, &edited_text).unwrap();

    let run = doctor_run(&vault, &full_options(false, false)).unwrap();
    let check = run
        .events
        .iter()
        .find(|event| event.id == "issue-id-address")
        .expect("the id-address check always reports");
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: false, .. }
        ),
        "both states are findings: {check:?}"
    );
    assert!(
        check.lines.iter().any(|row| row.contains("[ID-ADDRESS]")
            && row.contains("renamed-by-hand.md")
            && row.contains(&renamed.id)),
        "the renamed file is named with its id: {:?}",
        check.lines
    );
    assert!(
        check.lines.iter().any(|row| row.contains("[ID-ADDRESS]")
            && row.contains(&edited_stem)
            && row.contains("NASK-zzzzzz")),
        "the hand-edited id is named with its stem: {:?}",
        check.lines
    );
    assert!(!run.healthy, "a report-only finding is not healthy");

    // Report-only: a fix run moves neither address, because both are
    // referenced by other artefacts.
    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(hand_stem.exists(), "the stem is not renamed");
    assert_eq!(
        fs::read_to_string(&edited_path).unwrap(),
        edited_text,
        "the id is not rewritten"
    );
    let residual = fixed
        .events
        .iter()
        .find(|event| event.id == "issue-id-address")
        .expect("the id-address check always reports");
    assert!(
        matches!(
            residual.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: false, .. }
        ),
        "the finding survives the fix run: {residual:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A product doc whose frontmatter id was replaced by a hand-written one
/// (the state an earlier import left behind, or a hand edit): the id is
/// not a vault id, so it is not an address — the document stays
/// addressable by path and stem only. Doctor names the file and the
/// expected shape, and `--fix` re-mints the id without touching the
/// declared type, the path, the stem or the body.
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: seed, diagnose, dry run, fix and re-diagnose the same document"
)]
#[test]
fn doctor_flags_and_repairs_a_non_contract_doc_id() {
    let vault = init_vault("doc-id-format");
    let created = doc::create_doc(&vault, "doc", "Legacy Import", None).unwrap();
    let text = fs::read_to_string(&created.path).unwrap();
    let before = parse::set_frontmatter_key(&text, "id", "alpha-note").unwrap();
    fs::write(&created.path, &before).unwrap();
    let stem = created
        .path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap()
        .to_string();

    // The invariant the repair must not regress: the document keeps its
    // kind and its stem address; only the id address is withheld.
    assert_eq!(
        resolve_doc(&vault, &stem).unwrap().kind(),
        TargetKind::ImportedDoc,
        "the declared type keeps the document a doc"
    );
    assert!(
        matches!(
            resolve_doc(&vault, "alpha-note"),
            Err(TargetError::NotFound(_))
        ),
        "a non-contract id is not an address"
    );

    // Diagnose: the finding names the file, the id and the expected shape.
    let diagnose = doctor_run(&vault, &full_options(false, false)).unwrap();
    let check = diagnose
        .events
        .iter()
        .find(|event| event.id == "doc-id-format")
        .expect("the id-format check always reports");
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: false, .. }
        ),
        "a non-contract id is a finding: {check:?}"
    );
    assert!(
        check.lines.iter().any(|row| row.contains("[ID-FORMAT]")
            && row.contains("legacy-import.md")
            && row.contains("alpha-note")
            && row.contains("NASK-xxxxxx")),
        "the finding names the file, the id and the expected shape: {:?}",
        check.lines
    );

    // Dry run: planned, nothing written.
    let planned = doctor_run(&vault, &full_options(true, true)).unwrap();
    assert!(
        planned
            .events
            .iter()
            .any(|event| event.lines.iter().any(|line| {
                line.contains("would re-generate") && line.contains("legacy-import.md")
            })),
        "the dry run plans the re-generation"
    );
    assert_eq!(
        fs::read_to_string(&created.path).unwrap(),
        before,
        "a dry run must not rewrite the document"
    );

    // Fix: the id is re-minted, everything else is byte-identical.
    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(
        fixed.events.iter().any(|event| {
            event
                .lines
                .iter()
                .any(|line| line.contains("re-generated") && line.contains("alpha-note"))
        }),
        "the repair names the old id"
    );
    let after = fs::read_to_string(&created.path).unwrap();
    let parsed = parse::Document::parse(&after).unwrap();
    let frontmatter = parsed.frontmatter.as_ref().expect("frontmatter present");
    let fresh = frontmatter
        .get(Value::String("id".to_string()))
        .and_then(Value::as_str)
        .expect("the document still carries an id");
    assert!(
        fresh.strip_prefix("NASK-").is_some_and(|suffix| {
            suffix.len() == 6
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        }),
        "the fresh id has the vault contract shape: {fresh:?}"
    );
    assert_eq!(
        frontmatter
            .get(Value::String("type".to_string()))
            .and_then(Value::as_str),
        Some("doc"),
        "the declared type survives the repair"
    );
    assert_eq!(
        after,
        before.replace("alpha-note", fresh),
        "the repair changes the id and nothing else"
    );
    assert_eq!(
        resolve_doc(&vault, fresh).unwrap().path(),
        &created.path,
        "the document is addressable by its new id"
    );
    assert_eq!(
        resolve_doc(&vault, &stem).unwrap().path(),
        &created.path,
        "the stem address survives the repair"
    );

    // A second diagnose is clean.
    let after_run = doctor_run(&vault, &full_options(false, false)).unwrap();
    let check = after_run
        .events
        .iter()
        .find(|event| event.id == "doc-id-format")
        .unwrap();
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: true, .. }
        ),
        "the finding is gone after the repair: {check:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Two documents claiming one contract-shaped id: the id is an address
/// claimed twice, which resolution refuses loudly — and nothing documents
/// which of the two should lose its id. Doctor flags both files and the
/// id, report-only: a fix run writes neither document.
#[test]
fn doctor_flags_two_documents_sharing_one_id_report_only() {
    let vault = init_vault("doc-id-duplicate");
    let first = doc::create_doc(&vault, "doc", "First Claimant", None).unwrap();
    let id = first.field_str("id").unwrap();
    let first_text = fs::read_to_string(&first.path).unwrap();
    let second_path = vault.docs_dir().join("knowledge/second-claimant.md");
    let second_text = first_text.replace("First Claimant", "Second Claimant");
    fs::create_dir_all(second_path.parent().unwrap()).unwrap();
    fs::write(&second_path, &second_text).unwrap();

    assert!(
        matches!(resolve_doc(&vault, &id), Err(TargetError::Ambiguous { .. })),
        "the shared id is ambiguous at resolution"
    );

    let run = doctor_run(&vault, &full_options(false, false)).unwrap();
    let check = run
        .events
        .iter()
        .find(|event| event.id == "doc-id-duplicates")
        .expect("the duplicate check always reports");
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "a document id duplicate is a report-only finding: {check:?}"
    );
    assert!(
        check.lines.iter().any(|row| row.contains("[ID-DUPLICATE]")
            && row.contains(&id)
            && row.contains("first-claimant.md")
            && row.contains("second-claimant.md")),
        "the finding names the id and both files: {:?}",
        check.lines
    );

    // Report-only: neither document is rewritten.
    doctor_run(&vault, &full_options(true, false)).unwrap();
    assert_eq!(
        fs::read_to_string(&first.path).unwrap(),
        first_text,
        "the first claimant keeps its id"
    );
    assert_eq!(
        fs::read_to_string(&second_path).unwrap(),
        second_text,
        "the second claimant keeps its id"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// `hydrate` re-materialises an archived record and keeps it in the archive,
/// so one id has a live file and a record — a documented state, not a
/// duplicate. The index already treats it as legitimate ("the live file
/// wins"); doctor must agree, or a healthy vault fails `doctor` for ever
/// with no repair that clears it.
#[test]
fn doctor_stays_healthy_after_a_hydrate() {
    let vault = init_vault("hydrate-healthy");
    // Complete the scaffold a real `init` leaves behind (the scoped ignore
    // files and a built index), so the only thing this test measures is the
    // hydrate.
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::create_dir_all(vault.issues_dir()).unwrap();
    doctor_run(&vault, &full_options(true, false)).unwrap();

    let mut issue = issue::create_issue(&vault, "Archive me", None).unwrap();
    issue.close("done", "2026-09-01T10:00:00Z", false).unwrap();
    issue::write_issue(&vault, &issue).unwrap();
    assert!(
        vault
            .issues_dir()
            .join(".archive")
            .join("closed.jsonl")
            .is_file(),
        "the close flow archives the record"
    );

    let report = archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &archive::HydrateOptions::default(),
        false,
    )
    .unwrap();
    assert_eq!(report.hydrated.len(), 1, "one id hydrated");
    // Keep the derived index current, as a vault in use would be.
    nask_core::index::build(&vault).unwrap();

    let run = doctor_run(&vault, &full_options(false, false)).unwrap();
    let check = run
        .events
        .iter()
        .find(|event| event.id == "issue-id-duplicates")
        .expect("the duplicate check always reports");
    assert!(
        matches!(
            check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: true, .. }
        ),
        "a hydrated issue is not a duplicate: {check:?}"
    );
    let unhealthy: Vec<Vec<String>> = run
        .events
        .iter()
        .filter(|event| {
            matches!(
                event.kind,
                nask_core::doctor::DoctorEventKind::Check { healthy: false, .. }
            )
        })
        .map(|event| event.lines.clone())
        .collect();
    assert!(
        run.healthy,
        "doctor must report a hydrated vault healthy: {unhealthy:?}"
    );
}

/// The id repair is a document write like any other: it must go through the
/// shared atomic seam (same-directory temp + rename), never a bare
/// `fs::write`, which truncates in place and can leave the document empty
/// after a crash. A rename replaces the inode; a truncate does not.
#[cfg(unix)]
#[test]
fn the_id_repair_writes_through_the_atomic_seam() {
    use std::os::unix::fs::MetadataExt;

    let vault = init_vault("id-repair-atomic");
    let issue = seed_issue_id_collision(&vault);
    let doc_path = vault.docs_dir().join("knowledge/collides.md");
    let before = fs::metadata(&doc_path).unwrap().ino();

    let run = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(
        run.events
            .iter()
            .any(|event| event.id == "hygiene"
                && event.lines.iter().any(|l| l.contains("re-generated"))),
        "the repair ran"
    );

    let text = fs::read_to_string(&doc_path).unwrap();
    assert!(
        !text.contains(&issue.id),
        "the repair replaced the colliding id"
    );
    let after = fs::metadata(&doc_path).unwrap().ino();
    assert_ne!(
        before, after,
        "the repair must replace the file (temp + rename), not truncate it in place"
    );
}

// ---------------------------------------------------------------------------
// The in-place register: doctor reports the register-versus-tree findings
// (a deleted entry is a finding, never a load error).
// ---------------------------------------------------------------------------

/// The rows of the `managed` check.
fn managed_rows(vault: &Vault) -> Vec<String> {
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
        .find(|event| event.id == "managed")
        .map_or_else(
            || panic!("the managed check must run in the full catalogue"),
            |event| event.lines.clone(),
        )
}

#[test]
fn doctor_reports_a_stale_registered_entry_by_path() {
    let vault = init_vault("managed-stale");
    let mut config = fs::read_to_string(vault.root.join(".nask/nask.yaml")).unwrap();
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(vault.root.join(".nask/nask.yaml"), config).unwrap();

    let rows = managed_rows(&vault);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("MANAGED-STALE"), "{rows:?}");
    assert!(rows[0].contains("README.md"), "{rows:?}");
    assert!(rows[0].contains("raw"), "{rows:?}");
}

#[test]
fn doctor_is_clean_for_a_registered_file_that_resolves() {
    let vault = init_vault("managed-clean");
    let mut config = fs::read_to_string(vault.root.join(".nask/nask.yaml")).unwrap();
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(vault.root.join(".nask/nask.yaml"), config).unwrap();
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();

    let rows = managed_rows(&vault);
    assert_eq!(rows, vec!["managed: ok".to_string()], "{rows:?}");
}

#[test]
fn doctor_stale_readme_entry_names_the_declared_type_in_the_remedy() {
    let vault = init_vault("managed-stale-readme");
    append_config(&vault, "managed_paths:\n  README.md: readme\n");
    let rows = managed_rows(&vault);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].contains("nask doc import <new-path> --type readme"),
        "the remedy names the declared type: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_reports_an_unknown_declared_type_as_a_report_only_finding() {
    let vault = init_vault("managed-unknown-type");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    append_config(&vault, "managed_paths:\n  README.md: gone-type\n");

    let rows = managed_rows(&vault);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("MANAGED-UNKNOWN-TYPE"), "{rows:?}");
    assert!(rows[0].contains("README.md"), "{rows:?}");
    assert!(rows[0].contains("gone-type"), "{rows:?}");

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    let check = check_event(&fixed, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "an unknown declared type is report-only: {check:?}"
    );
    assert!(
        repair_rows(&fixed, DoctorArea::Managed).is_empty(),
        "no repair touches the entry"
    );
    assert!(
        fs::read_to_string(vault.root.join(".nask/nask.yaml"))
            .unwrap()
            .contains("README.md: gone-type"),
        "the entry is left in place"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_fix_removes_a_gitignored_unknown_type_entry_without_a_residual_row() {
    let vault = init_vault("managed-gitignored-unknown");
    if !git_available() {
        return;
    }
    git_init(&vault.root);
    fs::write(vault.root.join(".gitignore"), "README.md\n").unwrap();
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    append_config(&vault, "managed_paths:\n  README.md: gone-type\n");

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    let check = check_event(&fixed, "managed");
    assert!(
        matches!(check.kind, DoctorEventKind::Check { healthy: true, .. }),
        "the entry is removed once and the later unknown-type row is suppressed: {check:?}"
    );
    assert_eq!(check.lines, vec!["managed: ok".to_string()], "{check:?}");
    assert!(
        !fs::read_to_string(vault.root.join(".nask/nask.yaml"))
            .unwrap()
            .contains("managed_paths"),
        "the entry is removed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_catalogue_places_managed_before_index() {
    let areas = DoctorArea::ALL;
    assert_eq!(areas.len(), 9, "{areas:?}");
    let managed = areas
        .iter()
        .position(|area| *area == DoctorArea::Managed)
        .expect("managed is a catalogue area");
    let index = areas
        .iter()
        .position(|area| *area == DoctorArea::Index)
        .expect("index is a catalogue area");
    assert_eq!(managed + 1, index, "{areas:?}");
    assert_eq!(
        index,
        areas.len() - 1,
        "index stays the last area: {areas:?}"
    );
    assert_eq!(DoctorArea::Managed.wire_name(), "managed");
    assert!(DoctorArea::Managed.is_vault_level());
    assert_eq!(DoctorArea::from_wire("managed"), Some(DoctorArea::Managed));
}

#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end managed scenario: diagnose, dry run, fix, second run"
)]
#[test]
fn doctor_managed_fix_removes_a_stale_entry_and_reports_the_removal() {
    let vault = init_vault("managed-stale-fix");
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!(
            "{config}# Keep this comment.\nauthor: kept\nmanaged_paths:\n  README.md: raw\n  GONE.md: raw\n"
        ),
    )
    .unwrap();
    fs::write(vault.root.join("NOTES.md"), "# Unrelated note\n").unwrap();
    let before_tree = tree_snapshot(&vault.root);
    let before_files = vault_tree_without_nask(&vault.root);
    let before_config = fs::read_to_string(&config_path).unwrap();

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    let diagnosed = check_event(&diagnose, "managed");
    assert!(
        matches!(
            diagnosed.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "the stale entries are a fixable finding: {diagnosed:?}"
    );
    assert_eq!(diagnosed.lines.len(), 2, "{:?}", diagnosed.lines);
    assert!(
        diagnosed
            .lines
            .iter()
            .all(|row| row.contains("MANAGED-STALE")
                && row.contains("nask doc import <new-path> --type raw")),
        "every row names the moved-file remedy: {:?}",
        diagnosed.lines
    );
    assert!(
        diagnosed.lines.iter().any(|row| row.contains("README.md"))
            && diagnosed.lines.iter().any(|row| row.contains("GONE.md")),
        "the rows name both paths: {:?}",
        diagnosed.lines
    );

    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, true)).unwrap();
    assert!(
        planned.healthy,
        "the plan projects healthy: {:?}",
        planned.events
    );
    let planned_rows = repair_rows(&planned, DoctorArea::Managed);
    assert_eq!(planned_rows.len(), 2, "{planned_rows:?}");
    for key in ["README.md", "GONE.md"] {
        assert!(
            planned_rows
                .iter()
                .any(|row| row.starts_with(&format!("managed: would remove {key} ("))),
            "the dry run plans the removal by path: {planned_rows:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(&config_path).unwrap(),
        before_config,
        "a dry run writes no config"
    );
    assert_eq!(
        tree_snapshot(&vault.root),
        before_tree,
        "a dry run leaves the document tree unchanged"
    );
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "a dry run leaves every other file unchanged"
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(fixed.healthy, "the fix converges: {:?}", fixed.events);
    let fixed_rows = repair_rows(&fixed, DoctorArea::Managed);
    assert_eq!(fixed_rows.len(), 2, "{fixed_rows:?}");
    for key in ["README.md", "GONE.md"] {
        assert!(
            fixed_rows
                .iter()
                .any(|row| row.starts_with(&format!("managed: removed {key} ("))),
            "the fix reports the removal by path: {fixed_rows:?}"
        );
    }
    assert_eq!(
        check_event(&fixed, "managed").lines,
        vec!["managed: ok".to_string()]
    );
    let after_config = fs::read_to_string(&config_path).unwrap();
    assert!(!after_config.contains("managed_paths"), "{after_config}");
    assert!(
        after_config.contains("# Keep this comment."),
        "{after_config}"
    );
    assert!(after_config.contains("author: kept"), "{after_config}");
    assert_eq!(
        tree_snapshot(&vault.root),
        before_tree,
        "the managed repair never writes a document file"
    );
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "the managed repair touches only .nask/nask.yaml: every other file is byte-identical"
    );

    let second = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(second.healthy);
    assert!(
        repair_rows(&second, DoctorArea::Managed).is_empty(),
        "a second fix run repairs nothing: {:?}",
        second.events
    );
}

/// Append a `managed_paths:` block declaring each key as `raw`.
fn append_managed_paths(vault: &Vault, keys: &[&str]) {
    let path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n");
    for key in keys {
        config.push_str("  ");
        config.push_str(key);
        config.push_str(": raw\n");
    }
    fs::write(path, config).unwrap();
}

/// Append raw config text to the vault config.
fn append_config(vault: &Vault, text: &str) {
    let path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str(text);
    fs::write(path, config).unwrap();
}

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn git_init(root: &std::path::Path) {
    let status = std::process::Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .expect("git init");
    assert!(status.success(), "git init must succeed");
}

fn git_commit_all(root: &std::path::Path, message: &str) {
    let add = std::process::Command::new("git")
        .current_dir(root)
        .args(["add", "-A"])
        .status()
        .expect("git add");
    assert!(add.success(), "git add must succeed");
    let commit = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Doctor Test",
            "-c",
            "user.email=doctor@example.com",
            "commit",
            "-q",
            "-m",
            message,
        ])
        .status()
        .expect("git commit");
    assert!(commit.success(), "git commit must succeed");
}

#[test]
fn doctor_managed_moved_file_finding_names_the_remedy_and_fix_removes_the_entry() {
    let vault = init_vault("managed-moved");
    let config_path = vault.root.join(".nask/nask.yaml");
    append_managed_paths(&vault, &["README.md"]);
    let moved_path = vault.root.join("GUIDE.md");
    let moved_before = b"# Guide\n\nMoved prose.\n";
    fs::write(&moved_path, moved_before).unwrap();
    let before_files = vault_tree_without_nask(&vault.root);

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    let check = check_event(&diagnose, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "{check:?}"
    );
    assert_eq!(check.lines.len(), 1, "{:?}", check.lines);
    let row = &check.lines[0];
    assert!(
        row.contains("MANAGED-STALE") && row.contains("README.md") && row.contains("raw"),
        "{row}"
    );
    assert!(
        row.contains("nask doc import <new-path> --type raw"),
        "the row names the moved-file remedy: {row}"
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert!(
        !vault.root.join("README.md").exists(),
        "nothing recreates the stale path"
    );
    assert_eq!(
        fs::read(&moved_path).unwrap(),
        moved_before.to_vec(),
        "the moved file is byte-identical"
    );
    let config = fs::read_to_string(&config_path).unwrap();
    assert!(!config.contains("managed_paths"), "{config}");
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "the moved file and every other repository file stay byte-identical"
    );
}

#[test]
fn doctor_managed_fix_removes_a_gitignored_entry_and_leaves_the_file() {
    let vault = init_vault("managed-gitignored");
    if !git_available() {
        return;
    }
    git_init(&vault.root);
    fs::write(vault.root.join(".gitignore"), "README.md\n").unwrap();
    let file_before = b"# Ignored file\n";
    fs::write(vault.root.join("README.md"), file_before).unwrap();
    append_managed_paths(&vault, &["README.md"]);
    let config_path = vault.root.join(".nask/nask.yaml");
    let before_files = vault_tree_without_nask(&vault.root);

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    let check = check_event(&diagnose, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "{check:?}"
    );
    assert_eq!(check.lines.len(), 1, "{:?}", check.lines);
    let row = &check.lines[0];
    assert!(
        row.contains("MANAGED-GITIGNORED")
            && row.contains("README.md")
            && row.contains("gitignore"),
        "the row names the path and the reason: {row}"
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    let rows = repair_rows(&fixed, DoctorArea::Managed);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].starts_with("managed: removed README.md ("),
        "the removal is reported by path: {rows:?}"
    );
    assert_eq!(
        fs::read(vault.root.join("README.md")).unwrap(),
        file_before.to_vec(),
        "the gitignored file is untouched"
    );
    let config = fs::read_to_string(&config_path).unwrap();
    assert!(!config.contains("managed_paths"), "{config}");
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "the gitignored file and the ignore rule stay byte-identical"
    );

    let second = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(second.healthy);
    assert!(
        repair_rows(&second, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
}

#[test]
fn doctor_managed_reports_a_frontmatter_carrying_file_as_report_only() {
    let vault = init_vault("managed-frontmatter");
    let config_path = vault.root.join(".nask/nask.yaml");
    append_managed_paths(&vault, &["README.md"]);
    let file_text = "---\ntype: \"raw\"\ntitle: \"Readme\"\n---\n\n# Readme\n";
    let file_path = vault.root.join("README.md");
    fs::write(&file_path, file_text).unwrap();
    let before_config = fs::read_to_string(&config_path).unwrap();
    let before_files = vault_tree_without_nask(&vault.root);

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    let check = check_event(&diagnose, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{check:?}"
    );
    assert_eq!(check.lines.len(), 1, "{:?}", check.lines);
    assert!(
        check.lines[0].contains("MANAGED-FRONTMATTER")
            && check.lines[0].contains("README.md")
            && check.lines[0].contains("byte 0"),
        "{:?}",
        check.lines
    );
    let baseline_rows = check.lines.clone();

    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, true)).unwrap();
    assert!(
        !planned.healthy,
        "the report-only finding stays: {:?}",
        planned.events
    );
    assert!(
        repair_rows(&planned, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    let planned_check = check_event(&planned, "managed");
    assert!(
        matches!(
            planned_check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{planned_check:?}"
    );
    assert_eq!(planned_check.lines, baseline_rows);
    assert_eq!(fs::read_to_string(&config_path).unwrap(), before_config);
    assert_eq!(fs::read_to_string(&file_path).unwrap(), file_text);

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(
        !fixed.healthy,
        "the report-only finding stays: {:?}",
        fixed.events
    );
    assert!(
        repair_rows(&fixed, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    let fixed_check = check_event(&fixed, "managed");
    assert!(
        matches!(
            fixed_check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{fixed_check:?}"
    );
    assert_eq!(fixed_check.lines, baseline_rows);
    assert_eq!(fs::read_to_string(&config_path).unwrap(), before_config);
    assert_eq!(fs::read_to_string(&file_path).unwrap(), file_text);
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "a report-only finding leaves every file byte-identical"
    );

    // A fenced example containing `---` is body content, not frontmatter.
    let vault = init_vault("managed-frontmatter-fenced");
    append_managed_paths(&vault, &["README.md"]);
    fs::write(
        vault.root.join("README.md"),
        "# Readme\n\n```yaml\n---\ntype: raw\n---\n```\n",
    )
    .unwrap();
    let run = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    assert!(run.healthy, "{:?}", run.events);
    assert_eq!(
        check_event(&run, "managed").lines,
        vec!["managed: ok".to_string()]
    );
}

#[test]
fn doctor_managed_reports_path_type_conflicts_and_symlinks_report_only() {
    // A key naming a directory.
    let vault = init_vault("managed-directory");
    fs::create_dir_all(vault.root.join("guides.md")).unwrap();
    append_managed_paths(&vault, &["guides.md"]);
    let config_path = vault.root.join(".nask/nask.yaml");
    let before_config = fs::read_to_string(&config_path).unwrap();
    let run = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(!run.healthy);
    let check = check_event(&run, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{check:?}"
    );
    assert!(
        check.lines[0].contains("MANAGED-DIRECTORY") && check.lines[0].contains("guides.md"),
        "{:?}",
        check.lines
    );
    assert!(
        repair_rows(&run, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    assert_eq!(fs::read_to_string(&config_path).unwrap(), before_config);
    assert!(vault.root.join("guides.md").is_dir());

    // An ancestor that is a file, not a directory.
    let vault = init_vault("managed-ancestor");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    append_managed_paths(&vault, &["README.md/nested.md"]);
    let config_path = vault.root.join(".nask/nask.yaml");
    let before_config = fs::read_to_string(&config_path).unwrap();
    let run = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(!run.healthy);
    let check = check_event(&run, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{check:?}"
    );
    assert!(
        check.lines[0].contains("MANAGED-ANCESTOR") && check.lines[0].contains("README.md"),
        "{:?}",
        check.lines
    );
    assert!(
        repair_rows(&run, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    assert_eq!(fs::read_to_string(&config_path).unwrap(), before_config);
    assert_eq!(
        fs::read_to_string(vault.root.join("README.md")).unwrap(),
        "# Readme\n"
    );

    #[cfg(unix)]
    {
        let vault = init_vault("managed-symlink");
        fs::write(vault.root.join("real.md"), "# Real\n").unwrap();
        std::os::unix::fs::symlink(vault.root.join("real.md"), vault.root.join("README.md"))
            .unwrap();
        append_managed_paths(&vault, &["README.md"]);
        let config_path = vault.root.join(".nask/nask.yaml");
        let before_config = fs::read_to_string(&config_path).unwrap();
        let run = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
        assert!(!run.healthy);
        let check = check_event(&run, "managed");
        assert!(
            matches!(
                check.kind,
                DoctorEventKind::Check {
                    healthy: false,
                    fixable: false
                }
            ),
            "{check:?}"
        );
        assert!(
            check.lines[0].contains("MANAGED-SYMLINK"),
            "{:?}",
            check.lines
        );
        assert!(
            repair_rows(&run, DoctorArea::Managed).is_empty(),
            "no managed repair is planned or applied"
        );
        assert_eq!(fs::read_to_string(&config_path).unwrap(), before_config);
        assert_eq!(
            fs::read_to_string(vault.root.join("real.md")).unwrap(),
            "# Real\n"
        );
        assert!(fs::symlink_metadata(vault.root.join("README.md")).is_ok());
    }
}

#[cfg(unix)]
#[test]
fn doctor_managed_reports_an_uninspectable_path_as_report_only() {
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("managed-inspect");
    let locked = vault.root.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    append_managed_paths(&vault, &["locked/README.md"]);
    let config_path = vault.root.join(".nask/nask.yaml");
    let before_config = fs::read_to_string(&config_path).unwrap();
    let inspectable = fs::symlink_metadata(locked.join("README.md")).is_ok();
    let run = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if inspectable {
        return;
    }
    let run = run.unwrap();
    assert!(!run.healthy);
    let check = check_event(&run, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{check:?}"
    );
    assert!(
        check.lines[0].contains("MANAGED-INSPECT") && check.lines[0].contains("locked/README.md"),
        "{:?}",
        check.lines
    );
    assert!(
        repair_rows(&run, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    assert_eq!(fs::read_to_string(&config_path).unwrap(), before_config);
}

#[test]
fn doctor_managed_variant_only_case_is_stale_and_report_only() {
    let vault = init_vault("managed-case-variant");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    append_managed_paths(&vault, &["readme.md"]);
    let config_path = vault.root.join(".nask/nask.yaml");
    let before_config = fs::read_to_string(&config_path).unwrap();
    let before_files = vault_tree_without_nask(&vault.root);

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    let check = check_event(&diagnose, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{check:?}"
    );
    assert_eq!(check.lines.len(), 1, "{:?}", check.lines);
    let row = &check.lines[0];
    assert!(row.contains("MANAGED-CASE"), "{row}");
    assert!(
        row.contains("readme.md") && row.contains("README.md"),
        "{row}"
    );
    assert!(row.contains("raw"), "{row}");
    assert!(row.contains("stale"), "{row}");
    assert!(row.contains("not rewritten"), "{row}");
    assert!(row.contains("variant") && row.contains("offered"), "{row}");

    for (label, plan) in [("dry run", true), ("fix", false)] {
        let run = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, plan)).unwrap();
        assert!(!run.healthy, "{label}: the report-only finding stays");
        assert!(
            repair_rows(&run, DoctorArea::Managed).is_empty(),
            "{label}: no managed repair is planned or applied"
        );
        let checked = check_event(&run, "managed");
        assert!(
            matches!(
                checked.kind,
                DoctorEventKind::Check {
                    healthy: false,
                    fixable: false
                }
            ),
            "{label}: {checked:?}"
        );
        assert_eq!(checked.lines, check.lines, "{label}");
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            before_config,
            "{label}: the key is untouched byte-for-byte"
        );
    }
    assert_eq!(
        fs::read_to_string(vault.root.join("README.md")).unwrap(),
        "# Readme\n"
    );
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "the variant-only entry leaves every file byte-identical"
    );
}

#[test]
fn doctor_full_fix_reads_nask_yaml_after_an_earlier_area_writes_it() {
    let vault = init_vault("managed-reread");
    append_managed_paths(&vault, &["README.md"]);
    let config_path = vault.root.join(".nask/nask.yaml");
    let before = fs::read_to_string(&config_path).unwrap();
    assert!(
        !before.contains("status_fsm:"),
        "the fixture starts with the keyless workflow default"
    );

    let run = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(run.healthy, "{:?}", run.events);
    let workflow_rows = repair_rows(&run, DoctorArea::Workflow);
    assert!(
        workflow_rows
            .iter()
            .any(|row| row.contains("pinned explicit status config")),
        "the workflow area wrote nask.yaml first: {workflow_rows:?}"
    );
    let managed_rows = repair_rows(&run, DoctorArea::Managed);
    assert!(
        managed_rows
            .iter()
            .any(|row| row.starts_with("managed: removed README.md (")),
        "the managed area read the rewritten nask.yaml and still repaired: {managed_rows:?}"
    );
    let after = fs::read_to_string(&config_path).unwrap();
    assert!(
        after.contains("status_fsm:"),
        "the earlier pin landed: {after}"
    );
    assert!(
        !after.contains("managed_paths"),
        "the stale entry was removed: {after}"
    );
    assert_eq!(
        check_event(&run, "managed").lines,
        vec!["managed: ok".to_string()]
    );
}

#[test]
fn doctor_managed_handles_a_git_rm_stale_entry() {
    let vault = init_vault("managed-git-rm");
    if !git_available() {
        return;
    }
    git_init(&vault.root);
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    append_managed_paths(&vault, &["README.md"]);
    git_commit_all(&vault.root, "seed");
    let removed = std::process::Command::new("git")
        .current_dir(&vault.root)
        .args(["rm", "-q", "README.md"])
        .status()
        .expect("git rm");
    assert!(removed.success(), "git rm must succeed");
    assert!(!vault.root.join("README.md").exists());

    // The vault still opens and reports the stale entry by path.
    let vault = Vault::discover(&vault.root).unwrap();
    let before_files = vault_tree_without_nask(&vault.root);
    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Managed], false, false)).unwrap();
    let check = check_event(&diagnose, "managed");
    assert!(
        matches!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "{check:?}"
    );
    assert!(
        check
            .lines
            .iter()
            .any(|row| row.contains("MANAGED-STALE") && row.contains("README.md")),
        "{:?}",
        check.lines
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    let config = fs::read_to_string(vault.root.join(".nask/nask.yaml")).unwrap();
    assert!(!config.contains("managed_paths"), "{config}");
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "removing the stale entry writes no repository file"
    );
    let second = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(second.healthy);
}

#[test]
fn doctor_managed_index_rebuild_interaction_with_auto_off() {
    use nask_core::index::{self, Index, rebuild_pending};
    use nask_core::reindex::{self, IndexFreshness};

    let vault = init_vault("managed-index-auto-off");
    if !git_available() {
        return;
    }
    git_init(&vault.root);
    fs::write(vault.root.join(".gitignore"), "README.md\n").unwrap();
    fs::write(vault.root.join("README.md"), "# Registered body\n").unwrap();
    append_config(
        &vault,
        "status_fsm: false\nindex:\n  auto: false\nmanaged_paths:\n  README.md: raw\n",
    );
    index::build(&vault).unwrap();
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Fresh);
    let before_count = Index::open(&vault)
        .unwrap()
        .map_or(0, |open| open.doc_count());
    assert_eq!(before_count, 1, "the registered file is indexed");

    let managed = doctor_run(&vault, &area_options(&[DoctorArea::Managed], true, false)).unwrap();
    assert!(managed.healthy, "{:?}", managed.events);
    assert_eq!(
        reindex::freshness(&vault),
        IndexFreshness::Stale,
        "removing a resolvable register entry moves the fingerprint"
    );
    assert!(
        !rebuild_pending(&vault, false).unwrap(),
        "with index.auto: false a query path leaves the stale index alone"
    );
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Stale);

    // The diagnose face reports the stale index through the shared hint.
    let diagnose = doctor_run(&vault, &area_options(&[], false, false)).unwrap();
    let index_check = check_event(&diagnose, "index");
    assert!(
        matches!(
            index_check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "{index_check:?}"
    );
    assert!(
        index_check
            .lines
            .iter()
            .any(|row| row.contains("index: stale (run nask vault index rebuild to rebuild)")),
        "{:?}",
        index_check.lines
    );

    // A full fix run rebuilds and ends Fresh; the removed registered doc is
    // gone from the index.
    let fixed = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Fresh);
    let after_count = Index::open(&vault)
        .unwrap()
        .map_or(0, |open| open.doc_count());
    assert_eq!(
        after_count,
        before_count - 1,
        "the rebuilt index no longer holds the removed registered document"
    );
}

#[test]
fn doctor_full_fix_with_auto_off_rebuilds_after_managed_removal_in_the_same_run() {
    use nask_core::index::{self, Index};
    use nask_core::reindex::{self, IndexFreshness};

    let vault = init_vault("managed-full-auto-off");
    if !git_available() {
        return;
    }
    git_init(&vault.root);
    fs::write(vault.root.join(".gitignore"), "README.md\n").unwrap();
    fs::write(vault.root.join("README.md"), "# Registered body\n").unwrap();
    append_config(
        &vault,
        "status_fsm: false\nindex:\n  auto: false\nmanaged_paths:\n  README.md: raw\n",
    );
    let settled = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(settled.healthy, "{:?}", settled.events);
    // Re-arm a fingerprint-moving register defect on the settled tree.
    fs::write(vault.root.join("README.md"), "# Registered body\n").unwrap();
    append_managed_paths(&vault, &["README.md"]);
    index::build(&vault).unwrap();
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Fresh);
    let before_count = Index::open(&vault)
        .unwrap()
        .map_or(0, |open| open.doc_count());

    let fixed = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Fresh);
    assert!(
        repair_rows(&fixed, DoctorArea::Managed)
            .iter()
            .any(|row| row.starts_with("managed: removed README.md (")),
        "{:?}",
        repair_rows(&fixed, DoctorArea::Managed)
    );
    assert!(
        repair_rows(&fixed, DoctorArea::Index)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "{:?}",
        repair_rows(&fixed, DoctorArea::Index)
    );
    let managed_pos = fixed
        .events
        .iter()
        .position(|event| {
            event.area == Some(DoctorArea::Managed) && event.kind == DoctorEventKind::Repair
        })
        .expect("a managed repair ran");
    let index_pos = fixed
        .events
        .iter()
        .position(|event| event.area == Some(DoctorArea::Index))
        .expect("the index area ran");
    assert!(
        managed_pos < index_pos,
        "managed repairs run before the index check"
    );
    let after_count = Index::open(&vault)
        .unwrap()
        .map_or(0, |open| open.doc_count());
    assert_eq!(after_count, before_count - 1);
}

/// Every regular file under the vault root except nask's own storage
/// (`.nask/`) and git metadata: relative path plus bytes. A managed repair
/// may rewrite only `.nask/nask.yaml`, so this snapshot stays byte-identical
/// across a fix run — no other file is written, removed or added.
fn vault_tree_without_nask(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if dir == root && (name == ".nask" || name == ".git") {
                continue;
            }
            let file_type = entry.file_type().unwrap();
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            if file_type.is_dir() {
                walk(root, &path, out);
            } else if file_type.is_file() {
                out.push((relative, fs::read(&path).unwrap()));
            } else if file_type.is_symlink() {
                out.push((format!("{relative} -> symlink"), Vec::new()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// The managed repair action rows normalised to `(key, reason)` text: the
/// dry run's `would remove` and the fix's `removed` name the same key and
/// reason.
fn managed_remove_rows(run: &nask_core::doctor::DoctorRun) -> Vec<String> {
    repair_rows(run, DoctorArea::Managed)
        .into_iter()
        .filter_map(|row| {
            row.strip_prefix("managed: would remove ")
                .or_else(|| row.strip_prefix("managed: removed "))
                .map(str::to_string)
        })
        .collect()
}

/// Normalise absolute `(source, destination)` pairs to vault-relative paths
/// so two identically built fixtures compare by plan, not by temp root.
fn relative_pairs(root: &std::path::Path, pairs: &[(String, String)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(from, to)| {
            let relative = |path: &str| {
                std::path::Path::new(path)
                    .strip_prefix(root)
                    .map_or_else(|_| path.to_string(), |rest| rest.display().to_string())
            };
            (relative(from), relative(to))
        })
        .collect()
}

/// Build a settled composed fixture: baseline full fix, then plant a
/// gitignored register defect and an issue defect, then build the index so it
/// is Fresh on the defected on-disk tree.
fn build_composed_fixture(vault: &Vault, slide_slug: bool) {
    if git_available() {
        git_init(&vault.root);
    }
    let baseline = doctor_run(vault, &full_options(true, false)).unwrap();
    assert!(baseline.healthy, "baseline settle: {:?}", baseline.events);

    fs::write(vault.root.join(".gitignore"), "README.md\n").unwrap();
    fs::write(vault.root.join("README.md"), "# Registered body\n").unwrap();
    append_managed_paths(vault, &["README.md"]);

    let id = "NASK-a7c0m1";
    let open = vault.issues_dir().join("open");
    let closed = vault.issues_dir().join("closed");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&closed).unwrap();
    let stem = if slide_slug {
        id.to_string()
    } else {
        format!("{id}-composed-probe")
    };
    write_titled_issue(&open, &stem, id, IssueStatus::Closed, "Composed probe");

    nask_core::index::build(vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(vault),
        nask_core::reindex::IndexFreshness::Fresh,
        "the composed fixture starts with a fresh on-disk index"
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "one composed-run scenario checks the plan, the refusals and the index projection"
)]
#[test]
fn doctor_composed_full_run_dry_run_matches_fix_and_projects_the_index() {
    use nask_core::index::Index;

    if !git_available() {
        return;
    }
    for (label, slide_slug) in [("layout-defect", false), ("slugs-defect", true)] {
        let planned_vault = init_vault(&format!("managed-composed-plan-{label}"));
        build_composed_fixture(&planned_vault, slide_slug);
        let config_path = planned_vault.root.join(".nask/nask.yaml");
        let config_before = fs::read_to_string(&config_path).unwrap();
        let tree_before = tree_snapshot(&planned_vault.root);
        let count_before = Index::open(&planned_vault)
            .unwrap()
            .map_or(0, |open| open.doc_count());

        let planned = doctor_run(&planned_vault, &full_options(true, true)).unwrap();
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            config_before,
            "{label}: the dry run writes no config"
        );
        assert_eq!(
            tree_snapshot(&planned_vault.root),
            tree_before,
            "{label}: the dry run writes no document"
        );
        assert!(
            planned.healthy,
            "{label}: the composed projection converges: {:?}",
            planned.events
        );
        let planned_index = check_event(&planned, "index");
        assert!(
            matches!(
                planned_index.kind,
                DoctorEventKind::Check {
                    healthy: false,
                    fixable: true
                }
            ),
            "{label}: the dry run declines the freshness claim: {planned_index:?}"
        );
        assert!(
            planned_index
                .lines
                .iter()
                .any(|row| row.contains("would rebuild after the planned repairs")),
            "{label}: {:?}",
            planned_index.lines
        );
        assert!(
            planned_index
                .lines
                .iter()
                .all(|row| !row.contains("index: built") && !row.contains("index: ok")),
            "{label}: no freshness claim against the composed tree: {:?}",
            planned_index.lines
        );

        let fixed_vault = init_vault(&format!("managed-composed-fix-{label}"));
        build_composed_fixture(&fixed_vault, slide_slug);
        let fixed = doctor_run(&fixed_vault, &full_options(true, false)).unwrap();
        assert!(
            fixed.healthy,
            "{label}: the fix converges: {:?}",
            fixed.events
        );
        assert!(
            !managed_remove_rows(&planned).is_empty(),
            "{label}: the managed plan is non-empty"
        );
        assert_eq!(
            managed_remove_rows(&planned),
            managed_remove_rows(&fixed),
            "{label}: the managed removal plan equals the fix's"
        );
        assert_eq!(
            relative_pairs(&planned_vault.root, &layout_move_pairs(&planned)),
            relative_pairs(&fixed_vault.root, &layout_move_pairs(&fixed)),
            "{label}: the layout plan equals the fix's"
        );
        assert_eq!(
            relative_pairs(&planned_vault.root, &slug_move_pairs(&planned)),
            relative_pairs(&fixed_vault.root, &slug_move_pairs(&fixed)),
            "{label}: the slugs plan equals the fix's"
        );
        assert!(
            repair_rows(&fixed, DoctorArea::Index)
                .iter()
                .any(|row| row.starts_with("index: built")),
            "{label}: the fix rebuilds the index: {:?}",
            repair_rows(&fixed, DoctorArea::Index)
        );
        assert_eq!(
            nask_core::reindex::freshness(&fixed_vault),
            nask_core::reindex::IndexFreshness::Fresh,
            "{label}: the fixed index ends fresh"
        );
        let managed_pos = fixed
            .events
            .iter()
            .position(|event| {
                event.area == Some(DoctorArea::Managed) && event.kind == DoctorEventKind::Repair
            })
            .unwrap_or_else(|| panic!("{label}: a managed repair ran: {:?}", fixed.events));
        let index_pos = fixed
            .events
            .iter()
            .position(|event| event.area == Some(DoctorArea::Index))
            .unwrap_or_else(|| panic!("{label}: the index area ran: {:?}", fixed.events));
        assert!(
            managed_pos < index_pos,
            "{label}: managed repairs precede the index check"
        );
        let count_after = Index::open(&fixed_vault)
            .unwrap()
            .map_or(0, |open| open.doc_count());
        assert_eq!(
            count_after,
            count_before - 1,
            "{label}: the post-fix index reflects the repaired register"
        );
        let config = fs::read_to_string(fixed_vault.root.join(".nask/nask.yaml")).unwrap();
        assert!(
            !config.contains("managed_paths"),
            "{label}: the register entry was removed: {config}"
        );
    }
}

#[test]
fn doctor_composed_full_run_report_only_refusal_equals_between_dry_run_and_fix() {
    let planned_vault = init_vault("managed-composed-refusal-plan");
    let fixed_vault = init_vault("managed-composed-refusal-fix");
    for vault in [&planned_vault, &fixed_vault] {
        let baseline = doctor_run(vault, &full_options(true, false)).unwrap();
        assert!(baseline.healthy, "baseline settle: {:?}", baseline.events);
        // A report-only register finding (frontmatter at byte 0).
        fs::write(
            vault.root.join("GUIDE.md"),
            "---\ntype: \"raw\"\ntitle: \"Guide\"\n---\n\n# Guide\n",
        )
        .unwrap();
        append_managed_paths(vault, &["GUIDE.md"]);
        let id = "NASK-a7c0r1";
        let open = vault.issues_dir().join("open");
        let closed = vault.issues_dir().join("closed");
        fs::create_dir_all(&open).unwrap();
        fs::create_dir_all(&closed).unwrap();
        write_titled_issue(
            &open,
            &format!("{id}-probe"),
            id,
            IssueStatus::Closed,
            "Probe",
        );
        nask_core::index::build(vault).unwrap();
    }

    let planned = doctor_run(&planned_vault, &full_options(true, true)).unwrap();
    let fixed = doctor_run(&fixed_vault, &full_options(true, false)).unwrap();
    assert!(!planned.healthy, "{:?}", planned.events);
    assert!(!fixed.healthy, "{:?}", fixed.events);
    let planned_managed = check_event(&planned, "managed");
    let fixed_managed = check_event(&fixed, "managed");
    assert!(
        matches!(
            planned_managed.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{planned_managed:?}"
    );
    assert!(
        matches!(
            fixed_managed.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "{fixed_managed:?}"
    );
    assert_eq!(
        planned_managed.lines, fixed_managed.lines,
        "the report-only refusal row is byte-identical across modes"
    );
    assert!(
        repair_rows(&planned, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    assert!(
        repair_rows(&fixed, DoctorArea::Managed).is_empty(),
        "no managed repair is planned or applied"
    );
    assert_eq!(
        relative_pairs(&planned_vault.root, &layout_move_pairs(&planned)),
        relative_pairs(&fixed_vault.root, &layout_move_pairs(&fixed)),
        "the fixable plan still agrees"
    );
    // The refusal also keeps the index projection in step: the layout move
    // still forces a planned rebuild on both sides.
    assert!(
        check_event(&planned, "index")
            .lines
            .iter()
            .any(|row| row.contains("would rebuild after the planned repairs")),
        "{:?}",
        planned.events
    );
}

#[test]
fn doctor_stale_entry_only_removal_keeps_the_fresh_index_claim() {
    use nask_core::reindex::{self, IndexFreshness};

    let vault = init_vault("managed-stale-index-control");
    let baseline = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(baseline.healthy, "{:?}", baseline.events);
    append_managed_paths(&vault, &["GONE.md"]);
    nask_core::index::build(&vault).unwrap();
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Fresh);

    let areas = [DoctorArea::Managed, DoctorArea::Index];
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(planned.healthy, "{:?}", planned.events);
    let planned_index = check_event(&planned, "index");
    assert!(
        matches!(
            planned_index.kind,
            DoctorEventKind::Check { healthy: true, .. }
        ),
        "a stale-entry removal cannot move the fingerprint: {planned_index:?}"
    );
    assert_eq!(planned_index.lines, vec!["index: built".to_string()]);

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert!(
        repair_rows(&fixed, DoctorArea::Index).is_empty(),
        "the fix does not rebuild: {:?}",
        repair_rows(&fixed, DoctorArea::Index)
    );
    assert_eq!(
        check_event(&fixed, "index").lines,
        vec!["index: ok (fresh)".to_string()]
    );
    assert_eq!(reindex::freshness(&vault), IndexFreshness::Fresh);
}

/// `doctor fix` never writes a register entry — not to backfill sections,
/// not to normalize a skeleton, and not through the explicit document
/// scope. The register reports only, so the file is byte-identical after
/// both runs.
#[test]
fn doctor_fix_leaves_a_registered_file_untouched() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-doctor-registered-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    // Settle the derived scaffolding first so the snapshot below isolates
    // the registered repair's write scope.
    let settled = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(settled.healthy, "baseline settle: {:?}", settled.events);
    let path = vault.root.join("README.md");
    let before = "# Readme\n\n## Context\n\nAn authored layout with no nask sections.\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();
    let before_files = vault_tree_without_nask(&vault.root);

    let options = DoctorOptions {
        paths: &[],
        only: &[],
        fix: true,
        dry_run: false,
        skeleton_only: true,
        annotations: &[],
    };
    let run = doctor_run(&vault, &options).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the vault-wide repair leaves the registered file untouched"
    );
    // The register entry is live: the report carries its check.
    assert!(
        run.events.iter().any(|event| event.id == "managed"),
        "the managed-path check runs"
    );

    // The explicit document scope does not reach the file either.
    let paths = [PathBuf::from("README.md")];
    let options = DoctorOptions {
        paths: &paths,
        only: &[],
        fix: true,
        dry_run: false,
        skeleton_only: true,
        annotations: &[],
    };
    doctor_run(&vault, &options).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the explicit doc scope leaves the registered file untouched"
    );
    assert_eq!(
        vault_tree_without_nask(&vault.root),
        before_files,
        "the repair runs write no repository file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The repair belt refuses a register entry handed to the repairs
/// directly. The walk and the explicit document scope never reach one, so
/// this is the guard a direct caller meets: both repairs refuse by name
/// and the bytes never move.
#[test]
fn doctor_repairs_refuse_a_registered_file_directly() {
    let vault = init_vault("managed-repair-belt");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\n## Context\n\nAn authored layout with no nask sections.\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let error = backfill_doc_sections(&vault, &path).unwrap_err();
    assert!(
        matches!(&error, DoctorError::Registered(refused) if refused == &path),
        "the backfill refuses the register entry: {error}"
    );
    let error = normalize_doc_skeleton(&vault, &path).unwrap_err();
    assert!(
        matches!(&error, DoctorError::Registered(refused) if refused == &path),
        "the skeleton normalisation refuses the register entry: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "both repairs left the file byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The layout and slugs repairs refuse an occupied destination, project the
// fixpoint in a dry run, and report the residuals they leave
// ---------------------------------------------------------------------------

use nask_core::doctor::{DoctorArea, DoctorEvent, DoctorEventKind};

/// Doctor options for one area selection.
const fn area_options(only: &[DoctorArea], fix: bool, dry_run: bool) -> DoctorOptions<'_> {
    DoctorOptions {
        paths: &[],
        only,
        fix,
        dry_run,
        skeleton_only: false,
        annotations: &[],
    }
}

/// The one CHECK event with the given id (a repair event shares the area's
/// wire name, so the kind must be part of the match).
fn check_event<'a>(run: &'a nask_core::doctor::DoctorRun, id: &str) -> &'a DoctorEvent {
    run.events
        .iter()
        .find(|event| event.id == id && matches!(event.kind, DoctorEventKind::Check { .. }))
        .unwrap_or_else(|| panic!("missing check event {id:?}: {:?}", run.events))
}

/// The repair rows of one area, in order.
fn repair_rows(run: &nask_core::doctor::DoctorRun, area: DoctorArea) -> Vec<String> {
    run.events
        .iter()
        .filter(|event| event.area == Some(area) && event.kind == DoctorEventKind::Repair)
        .flat_map(|event| event.lines.clone())
        .collect()
}

/// Every repair row of the run, whatever its area — the hygiene repairs
/// carry none.
fn all_repair_rows(run: &nask_core::doctor::DoctorRun) -> Vec<String> {
    run.events
        .iter()
        .filter(|event| event.kind == DoctorEventKind::Repair)
        .flat_map(|event| event.lines.clone())
        .collect()
}

/// The move (or planned move) rows of the layout area — the scaffold
/// repairs share the area and are not moves.
fn layout_move_rows(run: &nask_core::doctor::DoctorRun) -> Vec<String> {
    repair_rows(run, DoctorArea::Layout)
        .into_iter()
        .filter(|row| row.starts_with("layout: moved ") || row.starts_with("layout: would move "))
        .collect()
}

/// A deterministic snapshot of a tree: every entry's relative path, plus a
/// regular file's bytes.
fn tree_snapshot(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    // The DOCUMENT tree: every markdown file under the content roots. The
    // derived state (index, lock files) and the scaffold's `.gitkeep`
    // markers are not documents a repair writes.
    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut Vec<(String, Option<Vec<u8>>)>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                walk(root, &path, out);
            } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "md") {
                out.push((rel, Some(fs::read(&path).unwrap())));
            } else if file_type.is_symlink() {
                out.push((format!("{rel} -> symlink"), None));
            }
        }
    }
    let mut out = Vec::new();
    for tree in ["issues", "docs"] {
        walk(root, &root.join(tree), &mut out);
    }
    out.sort();
    out
}

/// The bytes of one hand-written issue file: enough frontmatter for
/// `layout_findings` and `slug_migration_candidates`, plus a body.
fn issue_text(id: &str, status: IssueStatus) -> String {
    format!(
        "---\nid: \"{id}\"\ntitle: \"{id} title\"\ntype: \"task\"\nstatus: \"{}\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody {id}\n",
        issue::status_dir(status)
    )
}

/// Write one issue file at `dir/<stem>.md` carrying frontmatter `status`.
fn write_issue_file(dir: &std::path::Path, stem: &str, status: IssueStatus) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(format!("{stem}.md")), issue_text(stem, status)).unwrap();
}

/// D12 — the converging `a → b, b → c` chain leaves no LAYOUT finding after
/// the fix, and a second run performs no move. Both scan orders converge; the
/// layout check's `healthy` is the residual state, never "a repair ran". A
/// full-catalogue run still reports the surviving pair (`[ID-DUPLICATE]`);
/// `d12_doctor_full_run_reports_the_converged_duplicate` pins that face.
#[test]
fn d12_doctor_layout_chain_leaves_no_finding() {
    // `markdown_files` sorts by path, so the two chain orders are the two
    // ways the chain can sit against that order:
    //   opposing — the pair whose destination is still occupied is scanned
    //              first (`blocked` < `closed`, needs a second pass);
    //   aligned  — the pair whose destination is free is scanned first.
    for (name, first, second) in [
        (
            "opposing",
            ("blocked", IssueStatus::Closed),
            ("closed", IssueStatus::Deferred),
        ),
        (
            "aligned",
            ("closed", IssueStatus::Blocked),
            ("deferred", IssueStatus::Closed),
        ),
    ] {
        let vault = init_vault(&format!("g2b-chain-{name}"));
        for dir in ["blocked", "closed", "deferred"] {
            fs::create_dir_all(vault.issues_dir().join(dir)).unwrap();
        }
        let id = "NASK-cha1n5";
        write_issue_file(&vault.issues_dir().join(first.0), id, first.1);
        write_issue_file(&vault.issues_dir().join(second.0), id, second.1);

        let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
        assert!(
            run.healthy,
            "{name}: the chain converges, no finding remains"
        );
        let layout = check_event(&run, "layout");
        assert_eq!(
            layout.kind,
            DoctorEventKind::Check {
                healthy: true,
                fixable: true
            },
            "{name}: healthy is the residual state, not 'a repair ran'"
        );
        assert_eq!(layout.lines, vec!["layout: ok".to_string()]);
        assert_eq!(
            layout_move_rows(&run).len(),
            2,
            "{name}: both links of the chain move"
        );

        // A second run performs no move and stays healthy.
        let again = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
        assert!(again.healthy, "{name}: the fix is idempotent");
        assert_eq!(
            layout_move_rows(&again),
            Vec::<String>::new(),
            "{name}: a converged vault performs no move"
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

/// D12 — the symmetric `a ↔ b` case: both residuals stay reported, each
/// with the occupancy clause, and the run does not abort on the first
/// refusal. The area-scoped run is scoped to the layout residuals alone; a
/// full-catalogue run additionally reports the surviving pair through the
/// issue duplicate check (a different check from the docs-only one).
#[test]
fn d12_doctor_symmetric_duplicates_stay_findings_with_the_occupancy_clause() {
    let vault = init_vault("g2b-symmetric");
    for dir in ["blocked", "closed"] {
        fs::create_dir_all(vault.issues_dir().join(dir)).unwrap();
    }
    write_issue_file(
        &vault.issues_dir().join("blocked"),
        "NASK-5ymm01",
        IssueStatus::Closed,
    );
    write_issue_file(
        &vault.issues_dir().join("closed"),
        "NASK-5ymm01",
        IssueStatus::Blocked,
    );

    let before = tree_snapshot(&vault.root);
    let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(!run.healthy, "the symmetric case leaves findings");
    let layout = check_event(&run, "layout");
    assert!(
        matches!(layout.kind, DoctorEventKind::Check { healthy: false, .. }),
        "the check reports the residuals: {:?}",
        layout.kind
    );
    assert_eq!(layout.lines.len(), 2, "both directions are reported");
    for row in &layout.lines {
        assert!(
            row.starts_with("[LAYOUT] "),
            "the row keeps its shape: {row}"
        );
        assert!(
            row.contains(
                "is occupied — nothing was moved. Decide which copy is authoritative, then re-run."
            ),
            "the row carries the occupancy clause: {row}"
        );
    }
    assert_eq!(
        tree_snapshot(&vault.root),
        before,
        "a refusal writes nothing"
    );

    // The cross-cutting duplicate checks run only in a full catalogue. The
    // ISSUE check reports the surviving pair — the terminal state has no
    // repair; the DOCS-only check is a different check and does not fire
    // for issue files.
    let full = doctor_run(&vault, &full_options(false, false)).unwrap();
    let duplicate = full
        .events
        .iter()
        .find(|event| event.id == "issue-id-duplicates")
        .expect("a full run runs the issue duplicate check");
    assert!(
        matches!(
            duplicate.kind,
            DoctorEventKind::Check { healthy: false, .. }
        ),
        "the surviving pair is the finding: {duplicate:?}"
    );
    assert!(
        full.events
            .iter()
            .filter(|event| event.id == "doc-id-duplicates")
            .all(|event| matches!(event.kind, DoctorEventKind::Check { healthy: true, .. })),
        "issue files never enter the docs-only duplicate check: {:?}",
        full.events
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>()
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D3 — the dry run projects the same fixpoint the fix reaches: the
/// chain's would-move set equals the fix's moved set, the tree is
/// untouched, and the projection is healthy.
#[test]
fn d3_doctor_dry_run_projects_the_chain_the_fix_lands() {
    let vault = init_vault("g2b-projection");
    for dir in ["blocked", "closed", "deferred"] {
        fs::create_dir_all(vault.issues_dir().join(dir)).unwrap();
    }
    write_issue_file(
        &vault.issues_dir().join("blocked"),
        "NASK-pr0j01",
        IssueStatus::Closed,
    );
    write_issue_file(
        &vault.issues_dir().join("closed"),
        "NASK-pr0j01",
        IssueStatus::Deferred,
    );

    let before = tree_snapshot(&vault.root);
    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    assert!(planned.healthy, "the projection reaches the fix's fixpoint");
    assert_eq!(
        tree_snapshot(&vault.root),
        before,
        "a dry run writes nothing"
    );
    let would: Vec<String> = layout_move_rows(&planned)
        .into_iter()
        .map(|row| {
            row.trim_start_matches("layout: would move ")
                .trim_end_matches('.')
                .to_string()
        })
        .collect();
    assert_eq!(would.len(), 2, "the projection plans both moves: {would:?}");

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(fixed.healthy);
    let landed: Vec<String> = layout_move_rows(&fixed)
        .into_iter()
        .map(|row| {
            row.trim_start_matches("layout: moved ")
                .trim_end_matches('.')
                .to_string()
        })
        .collect();
    assert_eq!(
        landed, would,
        "the projected moves are exactly the fix's moves"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D3/D11 — dry run and fix emit the SAME occupied row, the run continues
/// past the refusal and repairs the movable finding beside it, and the
/// projection stays unhealthy.
#[test]
fn d3_doctor_dry_run_and_fix_emit_the_same_occupied_row() {
    let vault = init_vault("g2b-same-row");
    // Refused: `NASK-0cc001` belongs in `open/`, but an occupant holds the
    // canonical destination.
    write_issue_file(
        &vault.issues_dir().join("closed"),
        "NASK-0cc001",
        IssueStatus::Open,
    );
    write_issue_file(
        &vault.issues_dir().join("open"),
        "NASK-0cc001",
        IssueStatus::Open,
    );
    let occupant = fs::read(vault.issues_dir().join("open").join("NASK-0cc001.md")).unwrap();
    let refused_source = vault.issues_dir().join("closed").join("NASK-0cc001.md");
    let refused_bytes = fs::read(&refused_source).unwrap();
    // Movable: `NASK-m0v001` is loose in `issues/` and belongs in `open/`.
    write_issue_file(&vault.issues_dir(), "NASK-m0v001", IssueStatus::InProgress);

    let before = tree_snapshot(&vault.root);
    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    assert!(!planned.healthy, "the refusal keeps the dry run unhealthy");
    assert_eq!(
        tree_snapshot(&vault.root),
        before,
        "a dry run writes nothing"
    );
    let planned_rows = check_event(&planned, "layout").lines.clone();
    assert_eq!(planned_rows.len(), 1, "one residual: {planned_rows:?}");
    assert!(
        planned_rows[0].contains("is occupied — nothing was moved."),
        "the dry-run residual carries the clause: {planned_rows:?}"
    );
    assert!(
        layout_move_rows(&planned)
            .iter()
            .any(|row| row.contains("would move") && row.contains("NASK-m0v001")),
        "the projection plans the movable finding: {:?}",
        layout_move_rows(&planned)
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(!fixed.healthy, "the refusal leaves a finding");
    let fixed_rows = check_event(&fixed, "layout").lines.clone();
    assert_eq!(
        fixed_rows, planned_rows,
        "the refusal row is identical in --dry-run and --fix"
    );
    assert!(
        layout_move_rows(&fixed)
            .iter()
            .any(|row| row.contains("moved") && row.contains("NASK-m0v001")),
        "the run continues past the refusal and repairs the movable finding"
    );
    assert!(
        vault
            .issues_dir()
            .join("in_progress")
            .join("NASK-m0v001.md")
            .is_file(),
        "the movable finding landed"
    );
    assert_eq!(
        fs::read(vault.issues_dir().join("open").join("NASK-0cc001.md")).unwrap(),
        occupant,
        "the occupant is untouched"
    );
    assert_eq!(
        fs::read(&refused_source).unwrap(),
        refused_bytes,
        "the refused source stays put"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D1 — the `slugs` refusal row names both paths, states the contract, and
/// a second run is identical.
#[test]
fn d1_doctor_slugs_refusal_names_both_paths() {
    let vault = init_vault("g2b-slugs-row");
    let open = vault.issues_dir().join("open");
    fs::create_dir_all(&open).unwrap();
    let source = open.join("NASK-a1b2c3.md");
    fs::write(
        &source,
        "---\nid: \"NASK-a1b2c3\"\ntitle: \"First probe\"\ntype: \"task\"\nstatus: \"open\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n",
    )
    .unwrap();
    let occupant = open.join("NASK-a1b2c3-first-probe.md");
    fs::write(
        &occupant,
        "---\nid: \"NASK-a1b2c3\"\ntitle: \"The occupant\"\ntype: \"task\"\nstatus: \"open\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nanother body\n",
    )
    .unwrap();

    let run = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], true, false)).unwrap();
    assert!(!run.healthy);
    let rows = check_event(&run, "slugs").lines.clone();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows[0].contains(&source.display().to_string())
            && rows[0].contains(&occupant.display().to_string()),
        "both paths are named: {rows:?}"
    );
    assert!(
        rows[0].contains(
            "is occupied — nothing was renamed. Decide which copy is authoritative, then re-run."
        ),
        "the refusal states the contract: {rows:?}"
    );

    let again = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], true, false)).unwrap();
    assert_eq!(
        check_event(&again, "slugs").lines,
        rows,
        "a second run is identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D13 — bound exhaustion is an observable doctor error (the CLI maps it to
/// exit 2).
#[test]
fn d13_doctor_bound_exhaustion_is_an_error() {
    let vault = init_vault("g2b-bound");
    for dir in ["blocked", "closed"] {
        fs::create_dir_all(vault.issues_dir().join(dir)).unwrap();
    }
    write_issue_file(
        &vault.issues_dir().join("closed"),
        "NASK-b0und1",
        IssueStatus::Blocked,
    );
    let misplaced = vault.issues_dir().join("closed").join("NASK-b0und1.md");

    let hooks = nask_core::issue::RepairHooks {
        after_plan: &|_pass| {},
        after_pass: &|_pass| {
            let landed = vault.issues_dir().join("blocked").join("NASK-b0und1.md");
            if landed.is_file() {
                fs::rename(&landed, &misplaced).unwrap();
            }
        },
    };
    let error = nask_core::doctor::doctor_run_with_repair_hooks_for_test(
        &vault,
        &area_options(&[DoctorArea::Layout], true, false),
        &hooks,
    )
    .expect_err("a never-shrinking finding set exhausts the bound");
    assert!(
        matches!(
            error,
            DoctorError::Issue(nask_core::issue::IssueError::RepairNotConverging { .. })
        ),
        "the bound surfaces as a doctor error: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D14 — a genuine I/O failure after an earlier successful repair aborts the
/// run (exit 2 at the CLI) and the earlier move stays landed.
#[test]
fn d14_doctor_io_failure_after_an_earlier_move_is_an_error() {
    use std::os::unix::fs::PermissionsExt as _;
    let vault = init_vault("g2b-io");
    write_issue_file(&vault.issues_dir(), "NASK-i0f1a1", IssueStatus::Open);
    write_issue_file(&vault.issues_dir(), "NASK-i0f1a2", IssueStatus::Deferred);
    let read_only = vault.issues_dir().join("deferred");
    fs::create_dir_all(&read_only).unwrap();
    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&read_only, permissions).unwrap();

    let error = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false))
        .expect_err("the rename into a read-only dir fails");
    assert!(
        matches!(
            error,
            DoctorError::Issue(nask_core::issue::IssueError::Io(_)) | DoctorError::Io(_)
        ),
        "{error}"
    );
    assert!(
        vault
            .issues_dir()
            .join("open")
            .join("NASK-i0f1a1.md")
            .is_file(),
        "the earlier move stays landed"
    );

    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&read_only, permissions).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

/// D2 — the `--only layout` area repairs a misplaced copy when the canonical
/// destination is free, and the check's healthy flag follows the residual
/// state.
#[test]
fn d2_doctor_layout_repairs_a_free_destination() {
    let vault = init_vault("g2b-layout-free");
    write_issue_file(
        &vault.issues_dir().join("closed"),
        "NASK-f4ee01",
        IssueStatus::Open,
    );
    let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(run.healthy);
    assert_eq!(
        check_event(&run, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    assert!(
        vault
            .issues_dir()
            .join("open")
            .join("NASK-f4ee01.md")
            .is_file()
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D5 — a half-migrated vault repairs BOTH areas in one run, reports
/// healthy, and a second run performs no move and no rename.
#[test]
fn d5_doctor_repairs_layout_and_slugs_in_one_run() {
    let vault = init_vault("g2b-both-areas");
    // Layout's finding: frontmatter `open`, hand-placed in `closed/`. Its
    // stem already carries a slug, so the slug migration never claims it.
    let closed = vault.issues_dir().join("closed");
    fs::create_dir_all(&closed).unwrap();
    fs::write(
        closed.join("NASK-l4y0u1-loose-item.md"),
        "---\nid: \"NASK-l4y0u1\"\ntitle: \"Loose item\"\ntype: \"task\"\nstatus: \"open\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n",
    )
    .unwrap();
    // Slugs' finding: an id-only legacy stem whose status directory already
    // matches its frontmatter, so layout has nothing to say about it.
    let in_progress = vault.issues_dir().join("in_progress");
    fs::create_dir_all(&in_progress).unwrap();
    fs::write(
        in_progress.join("NASK-b2b2b2.md"),
        "---\nid: \"NASK-b2b2b2\"\ntitle: \"Third probe\"\ntype: \"task\"\nstatus: \"in_progress\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n",
    )
    .unwrap();

    let run = doctor_run(
        &vault,
        &area_options(&[DoctorArea::Layout, DoctorArea::Slugs], true, false),
    )
    .unwrap();
    assert!(run.healthy, "both areas repaired: {:?}", run.events);
    assert_eq!(
        check_event(&run, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    assert_eq!(
        check_event(&run, "slugs").lines,
        vec!["slugs: ok".to_string()]
    );
    assert!(
        vault
            .issues_dir()
            .join("open")
            .join("NASK-l4y0u1-loose-item.md")
            .is_file(),
        "the misplaced issue landed with its stem preserved"
    );
    assert!(
        in_progress.join("NASK-b2b2b2-third-probe.md").is_file(),
        "the legacy stem migrated"
    );
    assert!(!in_progress.join("NASK-b2b2b2.md").exists());

    // A second run moves nothing and renames nothing.
    let again = doctor_run(
        &vault,
        &area_options(&[DoctorArea::Layout, DoctorArea::Slugs], true, false),
    )
    .unwrap();
    assert!(again.healthy, "the second run is healthy");
    assert_eq!(layout_move_rows(&again), Vec::<String>::new());
    assert_eq!(
        repair_rows(&again, DoctorArea::Slugs),
        Vec::<String>::new(),
        "a converged slugs area performs no rename"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// The dry run projects the COMPOSED repair run, not each area against the
// pre-fix tree: layout's projected moves are the tree the slugs candidates
// and their destinations are read from
// ---------------------------------------------------------------------------

/// Write one issue file at `dir/<stem>.md` whose frontmatter carries an
/// explicit `id` and `title` — the pair the slug migration derives from.
fn write_titled_issue(
    dir: &std::path::Path,
    stem: &str,
    id: &str,
    status: IssueStatus,
    title: &str,
) {
    fs::create_dir_all(dir).unwrap();
    let text = format!(
        "---\nid: \"{id}\"\ntitle: \"{title}\"\ntype: \"task\"\nstatus: \"{}\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody {id}\n",
        issue::status_dir(status)
    );
    fs::write(dir.join(format!("{stem}.md")), text).unwrap();
}

/// The `(source, destination)` pairs of the layout area's move rows, in the
/// dry run's `would move … to …` form and the fix's `moved … to …` form.
fn layout_move_pairs(run: &nask_core::doctor::DoctorRun) -> Vec<(String, String)> {
    layout_move_rows(run)
        .into_iter()
        .filter_map(|row| {
            let rest = row
                .strip_prefix("layout: would move ")
                .or_else(|| row.strip_prefix("layout: moved "))?;
            rest.split_once(" to ")
                .map(|(from, to)| (from.to_string(), to.to_string()))
        })
        .collect()
}

/// The `(source, destination)` pairs of the slugs area's repair rows.
///
/// The two modes log one move in different grammars — `would rename … to …`
/// from a dry run, `… -> …` from a fix — and that user-visible grammar is
/// frozen, so comparisons must extract the paths a row names rather than
/// compare row text. Extracting both forms keeps the comparison honest: a
/// differing path, a dropped row, or an unparsed row still fails.
fn slug_move_pairs(run: &nask_core::doctor::DoctorRun) -> Vec<(String, String)> {
    repair_rows(run, DoctorArea::Slugs)
        .into_iter()
        .filter_map(|row| {
            let rest = row.strip_prefix("slug-migration: ")?;
            let rest = rest.strip_prefix("would rename ").unwrap_or(rest);
            rest.split_once(" to ")
                .or_else(|| rest.split_once(" -> "))
                .map(|(from, to)| (from.to_string(), to.to_string()))
        })
        .collect()
}

/// Assert that a dry run and a fix agree on an area's action plan: the same
/// number of rows, every row parsed into a `(source, destination)` pair, and
/// the same pairs in the same order.
///
/// The paths are compared, never the row text, because the slugs repair
/// ships two grammars by design (`would rename X to Y` in a dry run,
/// `X -> Y` in a fix) and that user-visible surface is frozen. Comparing the
/// extracted paths still fails on a differing path, a missing row, or a
/// summary that silently drops an unparsed row, without demanding a grammar
/// the product does not promise.
fn assert_action_plans_agree(
    label: &str,
    planned_rows: &[String],
    planned_pairs: &[(String, String)],
    fixed_rows: &[String],
    fixed_pairs: &[(String, String)],
) {
    assert_eq!(
        planned_rows.len(),
        fixed_rows.len(),
        "{label}: both modes report the same number of action rows: \
         {planned_rows:?} vs {fixed_rows:?}"
    );
    assert_eq!(
        planned_pairs.len(),
        planned_rows.len(),
        "{label}: every dry-run row names a source and a destination: {planned_rows:?}"
    );
    assert_eq!(
        fixed_pairs.len(),
        fixed_rows.len(),
        "{label}: every fix row names a source and a destination: {fixed_rows:?}"
    );
    assert_eq!(
        planned_pairs, fixed_pairs,
        "{label}: the two modes act on the same (source, destination) pairs: \
         {planned_rows:?} vs {fixed_rows:?}"
    );
}

/// D3 composed — one file that is both a layout finding and a slug
/// candidate, with an occupant at its POST-layout slug destination. The dry
/// run must project the fix's composed run: the layout move first, then the
/// refusal at the moved path — never a rename of the pre-layout path to a
/// directory the file leaves, and never `health: ok` where the fix refuses.
#[test]
fn d3_doctor_dry_run_projects_the_composed_refusal_the_fix_reports() {
    let vault = init_vault("g2b-composed-refusal");
    let open = vault.issues_dir().join("open");
    let blocked = vault.issues_dir().join("blocked");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&blocked).unwrap();
    let id = "NASK-c0m9s1";
    // The finding: frontmatter `blocked`, sitting in `open/`, id-only stem —
    // a layout finding AND a slug-migration candidate.
    write_titled_issue(&open, id, id, IssueStatus::Blocked, "Legacy probe");
    // The occupant at the post-layout slug destination.
    write_titled_issue(
        &blocked,
        "NASK-c0m9s1-legacy-probe",
        id,
        IssueStatus::Blocked,
        "Legacy probe",
    );
    let post_layout = blocked.join(format!("{id}.md"));
    let occupant = blocked.join("NASK-c0m9s1-legacy-probe.md");

    let before = tree_snapshot(&vault.root);
    let planned = doctor_run(
        &vault,
        &area_options(&[DoctorArea::Layout, DoctorArea::Slugs], true, true),
    )
    .unwrap();
    assert_eq!(
        tree_snapshot(&vault.root),
        before,
        "a dry run writes nothing"
    );
    assert!(
        !planned.healthy,
        "the composed run refuses: {:?}",
        planned.events
    );
    assert_eq!(
        check_event(&planned, "layout").lines,
        vec!["layout: ok".to_string()],
        "the layout move itself lands"
    );
    let planned_slug_rows = check_event(&planned, "slugs").lines.clone();
    assert_eq!(
        planned_slug_rows.len(),
        1,
        "one refusal, no projected rename: {planned_slug_rows:?}"
    );
    assert!(
        planned_slug_rows[0].contains(&post_layout.display().to_string())
            && planned_slug_rows[0].contains(&occupant.display().to_string()),
        "the refusal names the POST-layout source and the occupant: {planned_slug_rows:?}"
    );
    assert!(
        planned_slug_rows[0].contains("is occupied — nothing was renamed"),
        "{planned_slug_rows:?}"
    );
    assert!(
        !planned_slug_rows[0].contains(&open.display().to_string()),
        "no projection names the directory the file leaves: {planned_slug_rows:?}"
    );
    assert_eq!(
        slug_move_pairs(&planned),
        Vec::<(String, String)>::new(),
        "no mutually exclusive rename is projected: {:?}",
        repair_rows(&planned, DoctorArea::Slugs)
    );

    let fixed = doctor_run(
        &vault,
        &area_options(&[DoctorArea::Layout, DoctorArea::Slugs], true, false),
    )
    .unwrap();
    assert!(!fixed.healthy, "the fix refuses");
    assert_eq!(
        check_event(&fixed, "layout").lines,
        check_event(&planned, "layout").lines,
        "the layout rows agree"
    );
    assert_eq!(
        check_event(&fixed, "slugs").lines,
        planned_slug_rows,
        "the slug refusal row is identical in --dry-run and --fix"
    );
    assert_action_plans_agree(
        "slugs",
        &repair_rows(&planned, DoctorArea::Slugs),
        &slug_move_pairs(&planned),
        &repair_rows(&fixed, DoctorArea::Slugs),
        &slug_move_pairs(&fixed),
    );
    assert_action_plans_agree(
        "layout",
        &layout_move_rows(&planned),
        &layout_move_pairs(&planned),
        &layout_move_rows(&fixed),
        &layout_move_pairs(&fixed),
    );
    assert!(
        post_layout.is_file(),
        "the fix lands the move at the path the projection named"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D3 composed — the converging shape: the dry run projects the slug rename
/// at the POST-layout path, which is exactly the path the fix writes.
#[test]
fn d3_doctor_dry_run_projects_the_composed_post_layout_slug_path() {
    let vault = init_vault("g2b-composed-move");
    let open = vault.issues_dir().join("open");
    let in_progress = vault.issues_dir().join("in_progress");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&in_progress).unwrap();
    let id = "NASK-p0s7l1";
    write_titled_issue(&open, id, id, IssueStatus::InProgress, "Moving legacy");
    let post_layout = in_progress.join(format!("{id}.md"));
    let migrated = in_progress.join("NASK-p0s7l1-moving-legacy.md");

    let before = tree_snapshot(&vault.root);
    let planned = doctor_run(
        &vault,
        &area_options(&[DoctorArea::Layout, DoctorArea::Slugs], true, true),
    )
    .unwrap();
    assert!(
        planned.healthy,
        "the projection converges: {:?}",
        planned.events
    );
    assert_eq!(
        tree_snapshot(&vault.root),
        before,
        "a dry run writes nothing"
    );
    assert_eq!(
        slug_move_pairs(&planned),
        vec![(
            post_layout.display().to_string(),
            migrated.display().to_string()
        )],
        "the projection renames the post-layout path"
    );

    let fixed = doctor_run(
        &vault,
        &area_options(&[DoctorArea::Layout, DoctorArea::Slugs], true, false),
    )
    .unwrap();
    assert!(fixed.healthy);
    assert_action_plans_agree(
        "slugs",
        &repair_rows(&planned, DoctorArea::Slugs),
        &slug_move_pairs(&planned),
        &repair_rows(&fixed, DoctorArea::Slugs),
        &slug_move_pairs(&fixed),
    );
    assert_action_plans_agree(
        "layout",
        &layout_move_rows(&planned),
        &layout_move_pairs(&planned),
        &layout_move_rows(&fixed),
        &layout_move_pairs(&fixed),
    );
    assert!(migrated.is_file(), "the fix writes the projected path");
    fs::remove_dir_all(&vault.root).ok();
}

/// The slugs repair logs the same move in two grammars — a dry run's
/// `would rename … to …` and a fix's `… -> …` — and both are shipped
/// surfaces that a repair change must not alter. The modes are therefore
/// compared by the paths their rows name, plus the row count, so the plans
/// must agree while each mode keeps the grammar it ships.
#[test]
fn slug_action_rows_compare_by_paths_across_modes() {
    let vault = init_vault("g2b-slug-grammar");
    let open = vault.issues_dir().join("open");
    let id = "NASK-g2b001";
    write_titled_issue(&open, id, id, IssueStatus::Open, "Grammar probe");

    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], true, true)).unwrap();
    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], true, false)).unwrap();
    assert!(fixed.healthy, "the fix converges: {:?}", fixed.events);

    let from = open.join(format!("{id}.md"));
    let to = open.join("NASK-g2b001-grammar-probe.md");
    let planned_rows = repair_rows(&planned, DoctorArea::Slugs);
    let fixed_rows = repair_rows(&fixed, DoctorArea::Slugs);
    assert_eq!(planned_rows.len(), 1, "{planned_rows:?}");
    assert_eq!(fixed_rows.len(), 1, "{fixed_rows:?}");
    // The shipped grammar is part of the product surface: the dry run says
    // `would rename`, the fix says `->`, and neither is this test's to
    // change.
    assert!(
        planned_rows[0].starts_with("slug-migration: would rename "),
        "the dry run's shipped grammar: {planned_rows:?}"
    );
    assert!(
        fixed_rows[0].starts_with(&format!("slug-migration: {} -> ", from.display())),
        "the fix's shipped grammar: {fixed_rows:?}"
    );
    assert_action_plans_agree(
        "slugs",
        &planned_rows,
        &slug_move_pairs(&planned),
        &fixed_rows,
        &slug_move_pairs(&fixed),
    );
    assert_eq!(
        slug_move_pairs(&planned),
        vec![(from.display().to_string(), to.display().to_string())],
        "the plan names the legacy source and the slug destination"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D6 (rewritten) — the terminal state of a converged same-id two-copy
/// family is TWO correctly placed copies plus a report-only finding: a full
/// catalogue keeps `[ID-DUPLICATE]` and is never healthy (the CLI exits 1)
/// until an operator merges or deletes one copy. Both geometries are pinned:
/// the asymmetric chain converges (`--only layout` healthy), the symmetric
/// pair stays two refusals (`--only layout` unhealthy) — and both keep the
/// duplicate finding under a full run.
#[test]
fn d6_doctor_full_run_reports_the_duplicate_in_both_geometries() {
    let id = "NASK-ii0009";
    for (name, first, second) in [
        // Asymmetric chain: each copy's frontmatter names the other's
        // directory, so both land where they belong.
        (
            "asymmetric",
            ("blocked", IssueStatus::Closed),
            ("closed", IssueStatus::Deferred),
        ),
        // Symmetric pair: each frontmatter names the other copy's directory,
        // so both destinations are occupied and neither move lands.
        (
            "symmetric",
            ("blocked", IssueStatus::Closed),
            ("closed", IssueStatus::Blocked),
        ),
    ] {
        let vault = init_vault(&format!("g2b-d6-{name}"));
        for dir in ["blocked", "closed", "deferred"] {
            fs::create_dir_all(vault.issues_dir().join(dir)).unwrap();
        }
        write_issue_file(&vault.issues_dir().join(first.0), id, first.1);
        write_issue_file(&vault.issues_dir().join(second.0), id, second.1);

        let layout = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
        if name == "asymmetric" {
            assert!(layout.healthy, "{name}: the chain converges, no residual");
        } else {
            assert!(
                !layout.healthy,
                "{name}: both destinations are occupied, the residuals stay"
            );
        }

        // The full catalogue is the face that keeps the finding. `healthy`
        // false is the CLI's exit 1.
        let full = doctor_run(&vault, &full_options(false, false)).unwrap();
        assert!(!full.healthy, "{name}: a full run keeps the surviving pair");
        let duplicate = full
            .events
            .iter()
            .find(|event| event.id == "issue-id-duplicates")
            .unwrap_or_else(|| panic!("{name}: a full run runs the duplicate check"));
        assert!(
            matches!(
                duplicate.kind,
                DoctorEventKind::Check { healthy: false, .. }
            ),
            "{name}: the duplicate check is the finding: {duplicate:?}"
        );
        assert!(
            duplicate
                .lines
                .iter()
                .any(|row| row.contains("[ID-DUPLICATE]") && row.contains(id)),
            "{name}: the row names the id: {:?}",
            duplicate.lines
        );
        // The docs-only duplicate check is a different check and stays
        // silent for issue files.
        assert!(
            full.events
                .iter()
                .filter(|event| event.id == "doc-id-duplicates")
                .all(|event| matches!(event.kind, DoctorEventKind::Check { healthy: true, .. })),
            "{name}: issue files never enter the docs-only duplicate check"
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

/// M11 — the fix path's layout rows derive from the finding set, not the
/// move plan: a finding the plan cannot express (an issue file that does
/// not fully parse has no derivable destination) still has a row, and the
/// dry run reports the same one.
#[test]
fn layout_doctor_fix_reports_a_finding_the_move_plan_cannot_express() {
    let vault = init_vault("g2b-unplannable");
    let closed = vault.issues_dir().join("closed");
    fs::create_dir_all(&closed).unwrap();
    // Missing the mandatory `type`: the frontmatter `status` still parses,
    // so the file is a layout finding, but no canonical destination can be
    // derived from bytes that do not parse as an issue.
    fs::write(
        closed.join("NASK-xx0024-no-type.md"),
        "---\nid: \"NASK-xx0024\"\ntitle: \"No type\"\nstatus: \"open\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nx\n",
    )
    .unwrap();

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(!fixed.healthy, "the finding remains");
    let layout = check_event(&fixed, "layout");
    assert!(
        matches!(
            layout.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "the check reports the finding, never `layout: ok`, and the fix cannot repair it: \
         {layout:?}"
    );
    assert_eq!(layout.lines.len(), 1, "{:?}", layout.lines);
    assert!(
        layout.lines[0].starts_with("[LAYOUT] ") && layout.lines[0].contains("NASK-xx0024-no-type"),
        "the row is the finding: {:?}",
        layout.lines
    );

    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    assert_eq!(
        check_event(&planned, "layout").lines,
        layout.lines,
        "the dry run reports the same row"
    );
    assert!(
        matches!(
            check_event(&planned, "layout").kind,
            DoctorEventKind::Check { fixable: false, .. }
        ),
        "the dry run agrees the finding is not repairable: {:?}",
        check_event(&planned, "layout")
    );

    // The diagnose face derives the same verdict: the JSON `fixable` field
    // is the projection's answer, not a third one.
    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Layout], false, false)).unwrap();
    let diagnosed = check_event(&diagnose, "layout");
    assert!(
        matches!(
            diagnosed.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "diagnose must not claim the fix repairs this finding: {diagnosed:?}"
    );
    assert_eq!(
        diagnosed.lines, layout.lines,
        "the diagnose rows stay the plain finding, without the fix-run refusal clause"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// M9/M11 — a symlink loop under `issues/` makes the full scan fail, so the
/// repair fails with the same error instead of skipping the path and
/// reporting a refusal row beside a tree the check cannot read.
#[cfg(unix)]
#[test]
fn layout_doctor_fix_surfaces_the_scan_error_a_symlink_loop_causes() {
    let vault = init_vault("g2b-loop");
    let open = vault.issues_dir().join("open");
    fs::create_dir_all(&open).unwrap();
    write_issue_file(&vault.issues_dir(), "NASK-l00p01", IssueStatus::Open);
    // A self-referential link: every read of it is ELOOP.
    std::os::unix::fs::symlink("NASK-l00p01.md", open.join("NASK-l00p01.md")).unwrap();

    let error = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false))
        .expect_err("the repair must not paper over a tree the scan cannot read");
    assert!(
        matches!(
            error,
            DoctorError::Issue(nask_core::issue::IssueError::Io(_))
        ),
        "the scan failure surfaces as an error, not a refusal: {error}"
    );
    // The dry run sees the same tree and fails the same way.
    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true));
    assert!(
        matches!(
            planned,
            Err(DoctorError::Issue(nask_core::issue::IssueError::Io(_)))
        ),
        "the projection fails on the same tree"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D3 — the composition applies only when both areas run: `--only slugs`
/// alone still enumerates the candidates from the real tree, and
/// `--only layout` alone still projects the layout plan alone.
#[test]
fn d3_doctor_dry_run_of_one_area_projects_that_area_alone() {
    let vault = init_vault("g2b-area-isolation");
    let open = vault.issues_dir().join("open");
    let blocked = vault.issues_dir().join("blocked");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&blocked).unwrap();
    let id = "NASK-i501at";
    write_titled_issue(&open, id, id, IssueStatus::Blocked, "Legacy probe");
    write_titled_issue(
        &blocked,
        "NASK-i501at-legacy-probe",
        id,
        IssueStatus::Blocked,
        "Legacy probe",
    );

    let slugs = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], true, true)).unwrap();
    assert!(
        slugs.healthy,
        "the era alone sees a free destination: {:?}",
        slugs.events
    );
    assert_eq!(
        slug_move_pairs(&slugs),
        vec![(
            open.join(format!("{id}.md")).display().to_string(),
            open.join("NASK-i501at-legacy-probe.md")
                .display()
                .to_string()
        )],
        "the slugs area alone projects the pre-layout rename"
    );
    assert_eq!(
        layout_move_rows(&slugs),
        Vec::<String>::new(),
        "no layout row is produced when the layout area is not selected"
    );

    let layout = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    assert!(layout.healthy);
    assert_eq!(
        layout_move_pairs(&layout),
        vec![(
            open.join(format!("{id}.md")).display().to_string(),
            blocked.join(format!("{id}.md")).display().to_string()
        )],
        "the layout area alone projects its own plan"
    );
    assert_eq!(
        slug_move_pairs(&layout),
        Vec::<(String, String)>::new(),
        "no slug row is produced when the slugs area is not selected"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D3 (index) — the derived index is the third area on the composed run. A
/// fresh index cannot stay fresh across the repairs' moves (its fingerprint
/// carries directory mtimes and register keys the moves change), and no
/// read-only projection can compute the post-repair fingerprint. So the dry
/// run must not claim freshness once it projects a move: it names the
/// rebuild, the fix performs it, and a second dry run on the repaired tree
/// reports the built index.
#[test]
fn d3_doctor_dry_run_index_row_follows_the_projected_moves() {
    let vault = init_vault("g2b-index-projection");
    let closed = vault.issues_dir().join("closed");
    fs::create_dir_all(&closed).unwrap();
    // A layout finding whose destination is free: the repair moves it.
    write_issue_file(&closed, "NASK-1ndex1", IssueStatus::Open);
    nask_core::index::build(&vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(&vault),
        nask_core::reindex::IndexFreshness::Fresh,
        "the index starts fresh"
    );

    let areas = [DoctorArea::Layout, DoctorArea::Slugs, DoctorArea::Index];
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(
        planned.healthy,
        "the projection is healthy: {:?}",
        planned.events
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(
            index.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "the dry run declines the freshness claim: {index:?}"
    );
    assert!(
        index.lines.iter().any(|row| row.contains("would rebuild")),
        "the row names the rebuild: {:?}",
        index.lines
    );
    assert!(
        index
            .lines
            .iter()
            .all(|row| !row.contains("index: built") && !row.contains("index: ok")),
        "no freshness is claimed against a tree the moves will replace: {:?}",
        index.lines
    );

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert!(fixed.healthy, "the fix converges: {:?}", fixed.events);
    assert!(
        repair_rows(&fixed, DoctorArea::Index)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "the fix rebuilds the index the dry run named: {:?}",
        repair_rows(&fixed, DoctorArea::Index)
    );

    // With the moves landed and the index rebuilt, nothing is projected and
    // the freshness claim is the real one again.
    let again = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(again.healthy);
    let index_again = check_event(&again, "index");
    assert!(
        matches!(
            index_again.kind,
            DoctorEventKind::Check { healthy: true, .. }
        ),
        "the settled tree reports the built index: {index_again:?}"
    );
    assert_eq!(index_again.lines, vec!["index: built".to_string()]);
    fs::remove_dir_all(&vault.root).ok();
}

/// D3 (index, slugs arm) — the freshness decline reaches the index area from
/// a SLUGS projection too, not only from a layout one. A slug-only projected
/// move makes the dry run decline the freshness claim and name the rebuild
/// the fix will perform; the fix rebuilds; a second dry run on the settled
/// tree reports the built index.
#[test]
fn d3_doctor_dry_run_index_row_follows_a_slugs_move() {
    let vault = init_vault("g2b-index-slug-projection");
    let open = vault.issues_dir().join("open");
    // A slug-only finding: the frontmatter status matches its directory, so
    // the layout area has nothing to project, and the id-only stem is a
    // slug-migration candidate.
    write_titled_issue(
        &open,
        "NASK-s1ug01",
        "NASK-s1ug01",
        IssueStatus::Open,
        "Legacy probe",
    );
    nask_core::index::build(&vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(&vault),
        nask_core::reindex::IndexFreshness::Fresh,
        "the index starts fresh"
    );

    let areas = [DoctorArea::Slugs, DoctorArea::Index];
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert_eq!(
        slug_move_pairs(&planned).len(),
        1,
        "the run projects one slug rename: {:?}",
        planned.events
    );
    assert!(
        planned.healthy,
        "the projected rebuild is a fixable plan, not a finding: {:?}",
        planned.events
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(
            index.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "the dry run declines the freshness claim: {index:?}"
    );
    assert!(
        index
            .lines
            .iter()
            .any(|row| row.contains("would rebuild after the planned repairs")),
        "the row names the rebuild the fix will perform: {:?}",
        index.lines
    );
    assert!(
        index
            .lines
            .iter()
            .all(|row| !row.contains("index: built") && !row.contains("index: ok")),
        "no freshness is claimed against a tree the move will replace: {:?}",
        index.lines
    );

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert!(fixed.healthy, "the fix converges: {:?}", fixed.events);
    assert!(
        repair_rows(&fixed, DoctorArea::Index)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "the fix rebuilds the index the dry run named: {:?}",
        repair_rows(&fixed, DoctorArea::Index)
    );
    assert!(
        open.join("NASK-s1ug01-legacy-probe.md").is_file(),
        "the fix performs the projected rename"
    );

    // With the move landed and the index rebuilt, nothing is projected and
    // the freshness claim is the real one again.
    let again = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(again.healthy);
    let index_again = check_event(&again, "index");
    assert!(
        matches!(
            index_again.kind,
            DoctorEventKind::Check { healthy: true, .. }
        ),
        "the settled tree reports the built index: {index_again:?}"
    );
    assert_eq!(index_again.lines, vec!["index: built".to_string()]);
    fs::remove_dir_all(&vault.root).ok();
}

/// The index decline is keyed on the run's plan, not on one area's
/// projection: a repair that writes a source the derived index fingerprints
/// makes the dry run decline the freshness claim whatever area plans it.
/// Each row runs the whole cycle against its own fixture: the area arms a
/// repair, the dry run declines, the fix rebuilds, and a second dry run on
/// the settled tree claims freshness again.
fn assert_index_declines_then_settles(vault: &Vault, areas: &[DoctorArea], label: &str) {
    nask_core::index::build(vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(vault),
        nask_core::reindex::IndexFreshness::Fresh,
        "{label}: the index starts fresh"
    );

    let planned = doctor_run(vault, &area_options(areas, true, true)).unwrap();
    let planned_repairs: Vec<String> = areas
        .iter()
        .filter(|area| **area != DoctorArea::Index)
        .flat_map(|area| repair_rows(&planned, *area))
        .collect();
    assert!(
        !planned_repairs.is_empty(),
        "{label}: the fixture arms a repair: {:?}",
        planned.events
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(
            index.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "{label}: the dry run declines the freshness claim: {index:?}"
    );
    assert!(
        index
            .lines
            .iter()
            .any(|row| row.contains("would rebuild after the planned repairs")),
        "{label}: the row names the rebuild the fix performs: {:?}",
        index.lines
    );
    assert!(
        index
            .lines
            .iter()
            .all(|row| !row.contains("index: built") && !row.contains("index: ok")),
        "{label}: no freshness is claimed against a tree the repairs will write: {:?}",
        index.lines
    );

    let fixed = doctor_run(vault, &area_options(areas, true, false)).unwrap();
    assert!(
        repair_rows(&fixed, DoctorArea::Index)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "{label}: the fix rebuilds the index the dry run named: {:?}",
        repair_rows(&fixed, DoctorArea::Index)
    );

    let again = doctor_run(vault, &area_options(areas, true, true)).unwrap();
    let index_again = check_event(&again, "index");
    assert!(
        matches!(
            index_again.kind,
            DoctorEventKind::Check { healthy: true, .. }
        ),
        "{label}: the settled tree reports the built index: {index_again:?}"
    );
    assert_eq!(
        index_again.lines,
        vec!["index: built".to_string()],
        "{label}: the freshness claim is the real one again"
    );
}

/// Archive compaction rewrites a closed log the index fingerprints (one
/// entry per archive file), so the dry run must decline the freshness claim
/// instead of calling the index fresh. An area with no repair to perform
/// writes nothing and cannot expose the defect.
#[test]
fn index_decline_covers_archive_compaction() {
    let vault = init_vault("g2b-index-archive");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    let template = closed_template(&vault, "Superseded template");
    // One superseded snapshot among three lines: the reclaim term fires the
    // compaction and the repair rewrites the log.
    let lines: Vec<String> = ["NASK-u0000A", "NASK-u0000A", "NASK-u0000B"]
        .iter()
        .map(|id| snapshot_line(&template, id, 600))
        .collect();
    write_closed_log(&vault, "closed.jsonl", &lines);

    assert_index_declines_then_settles(
        &vault,
        &[DoctorArea::Archive, DoctorArea::Index],
        "archive compaction",
    );
    let total_lines: usize = archive_shape(&vault)
        .iter()
        .map(|(_, bytes, _)| String::from_utf8_lossy(bytes).lines().count())
        .sum();
    assert_eq!(total_lines, 2, "the fix reclaims the superseded snapshot");
    fs::remove_dir_all(&vault.root).ok();
}

/// A plan that cannot run performs no write: a structurally broken closed
/// log makes the compaction plan error, so the dry run must keep the
/// freshness claim and the fix must not rebuild. The failed-plan row itself
/// keeps its report shape, and the log stays byte-identical.
#[test]
fn index_decline_ignores_an_archive_plan_error() {
    let vault = init_vault("g2b-index-archive-plan-error");
    write_doc_sections_config(&vault, "archive:\n  segment:\n    max_bytes: 65536");
    // The line cannot parse as an issue record, so the compaction plan
    // refuses to run (the repair never launders the line).
    write_closed_log(
        &vault,
        "closed.jsonl",
        &["{\"kind\":\"snapshot\"}".to_string()],
    );
    let before = archive_shape(&vault);
    nask_core::index::build(&vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(&vault),
        nask_core::reindex::IndexFreshness::Fresh
    );

    let areas = [DoctorArea::Archive, DoctorArea::Index];
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(
        all_repair_rows(&planned)
            .iter()
            .any(|row| row.starts_with("archive compact: ") && row.contains("would fail")),
        "the plan reports the failure it cannot run: {:?}",
        all_repair_rows(&planned)
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(index.kind, DoctorEventKind::Check { healthy: true, .. }),
        "a plan that cannot run writes nothing, so the claim stands: {index:?}"
    );
    assert_eq!(index.lines, vec!["index: built".to_string()]);

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert_eq!(
        archive_shape(&vault),
        before,
        "the failed plan and repair leave the log byte-identical"
    );
    assert!(
        !all_repair_rows(&fixed)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "the fix does not rebuild an index no write can stale: {:?}",
        all_repair_rows(&fixed)
    );
    assert_eq!(
        check_event(&fixed, "index").lines,
        vec!["index: ok (fresh)".to_string()]
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The sections backfill writes a document the index fingerprints (the docs
/// tree's per-tree aggregate). The fixture deletes a required section, so
/// the repair INSERTS a heading; an empty section is report-only and writes
/// nothing.
#[test]
fn index_decline_covers_sections_backfill() {
    let vault = init_vault("g2b-index-sections");
    let doc = doc::create_doc(&vault, "doc", "Backfill probe", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    let start = text
        .find("## Details")
        .expect("the built-in doc template ships `## Details`");
    let end = text
        .find("## Open questions")
        .expect("the built-in doc template ships `## Open questions`");
    fs::write(&doc.path, format!("{}{}", &text[..start], &text[end..])).unwrap();

    assert_index_declines_then_settles(
        &vault,
        &[DoctorArea::Sections, DoctorArea::Index],
        "sections backfill",
    );
    assert!(
        fs::read_to_string(&doc.path)
            .unwrap()
            .contains("## Details"),
        "the fix inserts the missing section"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The layout scaffold creates status directories and their `.gitkeep`
/// markers under the issues tree, which the index fingerprints through the
/// tree aggregate. The fixture starts from a vault with no issue tree at
/// all, so the scaffold is the only repair the run plans.
#[test]
fn index_decline_covers_layout_scaffold() {
    let vault = init_vault("g2b-index-scaffold");
    assert!(
        !vault.issues_dir().is_dir(),
        "a fresh vault carries no issue tree for the scaffold to find"
    );

    assert_index_declines_then_settles(
        &vault,
        &[DoctorArea::Layout, DoctorArea::Index],
        "layout scaffold",
    );
    assert!(
        vault.issues_dir().join("open").join(".gitkeep").is_file(),
        "the fix scaffolds the reachable status directories"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The other side of the class: a repair confined to files the index does
/// not fingerprint (`nask.yaml`) cannot move the staleness inputs, so the
/// dry run keeps the real freshness reading. A decline keyed on "any repair
/// at all" would promise a rebuild the fix does not perform.
#[test]
fn index_decline_ignores_config_only_repairs() {
    let vault = init_vault("g2b-index-config-only");
    nask_core::index::build(&vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(&vault),
        nask_core::reindex::IndexFreshness::Fresh
    );

    let areas = [DoctorArea::Workflow, DoctorArea::Index];
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(
        !repair_rows(&planned, DoctorArea::Workflow).is_empty(),
        "the fixture arms a config-only repair: {:?}",
        planned.events
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(index.kind, DoctorEventKind::Check { healthy: true, .. }),
        "a config-only repair keeps the freshness claim: {index:?}"
    );
    assert_eq!(index.lines, vec!["index: built".to_string()]);

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert!(
        repair_rows(&fixed, DoctorArea::Index).is_empty(),
        "the fix does not rebuild an index the write cannot stale: {:?}",
        repair_rows(&fixed, DoctorArea::Index)
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The hygiene repair is classified per target: `.nask/.gitignore` and the
/// repository-root `.gitignore` sit outside the index's walk, so reconciling
/// one must keep the freshness claim and the fix must not rebuild. The
/// content roots' own `.gitignore` files are the other half — their writes
/// move the tree aggregate — and the writing-area rows pin that side.
#[test]
fn index_decline_ignores_a_nask_tree_gitignore_repair() {
    let vault = init_vault("g2b-index-nask-gitignore");
    // Settle every repair the fresh vault plans, so the ignore-file
    // reconcile is the only repair the control run arms.
    let settled = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(settled.healthy, "{:?}", settled.events);
    let nask_ignore = vault.root.join(".nask").join(".gitignore");
    assert!(nask_ignore.is_file(), "the settle run writes it");
    nask_core::index::build(&vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(&vault),
        nask_core::reindex::IndexFreshness::Fresh
    );
    fs::remove_file(&nask_ignore).unwrap();

    let planned = doctor_run(&vault, &area_options(&[], true, true)).unwrap();
    assert!(
        all_repair_rows(&planned)
            .iter()
            .any(|row| row.starts_with("gitignore: would reconcile ")
                && row.ends_with(".nask/.gitignore")),
        "the fixture arms the `.nask` ignore-file repair: {:?}",
        all_repair_rows(&planned)
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(index.kind, DoctorEventKind::Check { healthy: true, .. }),
        "a `.nask/.gitignore` write cannot move the fingerprint: {index:?}"
    );
    assert_eq!(index.lines, vec!["index: built".to_string()]);

    let fixed = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert!(nask_ignore.is_file(), "the fix writes it");
    assert!(
        !all_repair_rows(&fixed)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "the fix does not rebuild an index the write cannot stale: {:?}",
        all_repair_rows(&fixed)
    );
    assert_eq!(
        check_event(&fixed, "index").lines,
        vec!["index: ok (fresh)".to_string()]
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A user rule appended directly after the scoped nask section is not
/// section drift and survives both `doctor` and `doctor fix`; on a stale
/// section the repair replaces only the shipped-vocabulary lines and
/// keeps the appended line.
#[test]
fn doctor_preserves_a_user_line_appended_directly_after_the_scoped_section() {
    let vault = init_vault("append-direct-doctor");
    let settled = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(settled.healthy, "{:?}", settled.events);

    let nask_ignore = vault.root.join(".nask").join(".gitignore");
    let current_file = format!("{}/my-rule\n", nask_core::resources::SCOPED_NASK_GITIGNORE);
    fs::write(&nask_ignore, &current_file).unwrap();

    let clean = doctor_run(&vault, &full_options(false, false)).unwrap();
    assert!(
        clean.healthy,
        "a user line after the current section is not a finding: {:?}",
        clean.events
    );
    let no_op = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(no_op.healthy, "{:?}", no_op.events);
    assert_eq!(
        fs::read_to_string(&nask_ignore).unwrap(),
        current_file,
        "doctor fix must leave the appended user line alone"
    );

    let stale_file = "# Nask derived state: index cache, operation locks and stale schema copies\n\
                      # stay local. Tracked alongside this file: nask.yaml (config) + templates/**.\n\
                      /index/\n\
                      /locks/\n\
                      /schema.yaml\n\
                      /my-rule\n";
    fs::write(&nask_ignore, stale_file).unwrap();

    let diagnose = doctor_run(&vault, &full_options(false, false)).unwrap();
    assert!(!diagnose.healthy, "a stale section is a finding");
    let gitignore = check_event(&diagnose, "gitignore");
    assert!(
        gitignore
            .lines
            .iter()
            .any(|row| row.starts_with("[GITIGNORE] ")
                && row.contains(".nask/.gitignore")
                && row.contains("differs")),
        "{:?}",
        gitignore.lines
    );

    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    let expected = format!("{}/my-rule\n", nask_core::resources::SCOPED_NASK_GITIGNORE);
    assert_eq!(
        fs::read_to_string(&nask_ignore).unwrap(),
        expected,
        "the stale section is replaced and the appended user line survives"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A scoped ignore file whose nask section differs from the shipped
/// section (a file written by an earlier release, or an edited block) is
/// a fixable `[GITIGNORE]` finding; `doctor fix` replaces the section in
/// place so the shipped patterns land without touching user bytes.
#[test]
fn doctor_reports_and_repairs_a_stale_scoped_ignore_section() {
    let vault = init_vault("stale-scoped-section");
    // Settle every other repair the fresh vault plans.
    let settled = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(settled.healthy, "{:?}", settled.events);

    let nask_ignore = vault.root.join(".nask").join(".gitignore");
    let stale = "# Nask derived state: index cache, operation locks and stale schema copies\n\
                 # stay local. Tracked alongside this file: nask.yaml (config) + templates/**.\n\
                 /index/\n\
                 /locks/\n\
                 /schema.yaml\n";
    let stale_file = format!("# user stay\n/scratch\n\n{stale}");
    fs::write(&nask_ignore, &stale_file).unwrap();

    let diagnose = doctor_run(&vault, &full_options(false, false)).unwrap();
    assert!(!diagnose.healthy, "a stale section is a finding");
    let gitignore = check_event(&diagnose, "gitignore");
    assert!(
        matches!(
            gitignore.kind,
            DoctorEventKind::Check { healthy: false, .. }
        ),
        "{gitignore:?}"
    );
    assert!(
        gitignore
            .lines
            .iter()
            .any(|row| row.starts_with("[GITIGNORE] ")
                && row.contains(".nask/.gitignore")
                && row.contains("differs")),
        "the finding names the file and the drift: {:?}",
        gitignore.lines
    );

    let planned = doctor_run(&vault, &full_options(true, true)).unwrap();
    assert!(
        all_repair_rows(&planned).iter().any(|row| {
            row.starts_with("gitignore: would reconcile ") && row.ends_with(".nask/.gitignore")
        }),
        "the dry run plans the reconcile: {:?}",
        all_repair_rows(&planned)
    );
    assert_eq!(
        fs::read_to_string(&nask_ignore).unwrap(),
        stale_file,
        "a dry run must not rewrite the file"
    );

    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert!(
        all_repair_rows(&fixed).iter().any(|row| {
            row.starts_with("gitignore: replaced the nask section in ")
                && row.ends_with(".nask/.gitignore")
        }),
        "the fix reports the in-place replacement: {:?}",
        all_repair_rows(&fixed)
    );
    assert_eq!(
        fs::read_to_string(&nask_ignore).unwrap(),
        format!(
            "# user stay\n/scratch\n\n{}",
            nask_core::resources::SCOPED_NASK_GITIGNORE
        ),
        "the section is replaced and user bytes survive"
    );
    let after = doctor_run(&vault, &full_options(false, false)).unwrap();
    assert!(after.healthy, "{:?}", after.events);
    fs::remove_dir_all(&vault.root).ok();
}

/// The sections repair is projected with the same pure backfill the fix
/// runs: a required section the type's template skeleton cannot supply is
/// reported by the fix, never written, so the dry run must name no repair
/// and must not promise the index rebuild a repair would imply.
#[test]
fn index_decline_ignores_an_unbackfillable_section() {
    let vault = init_vault("g2b-index-unbackfillable");
    // A registered type whose manifest requires a section its template
    // skeleton does not carry: the finding is a backfill candidate, but the
    // projection cannot insert anything.
    write_doc_sections_config(
        &vault,
        "doc_types:\n  probe:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"Nonsense\"\n        kind: required",
    );
    let template = vault
        .root
        .join(".nask")
        .join("templates")
        .join("docs")
        .join("probe")
        .join("probe.md");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::write(
        &template,
        "---\ntitle: \"{{ title }}\"\ntype: probe\n---\n\n# {{ title }}\n\n## Summary\n\n<summary>\n",
    )
    .unwrap();
    let doc = doc::create_doc(&vault, "probe", "Probe doc", None).unwrap();
    let body = fs::read_to_string(&doc.path).unwrap();
    assert!(
        !body.contains("Nonsense"),
        "the template skeleton does not carry the required section: {body}"
    );

    let areas = [DoctorArea::Sections, DoctorArea::Index];
    nask_core::index::build(&vault).unwrap();
    assert_eq!(
        nask_core::reindex::freshness(&vault),
        nask_core::reindex::IndexFreshness::Fresh
    );

    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(
        !all_repair_rows(&planned)
            .iter()
            .any(|row| row.starts_with("conformance: would backfill")),
        "the skeleton cannot supply the section, so the plan names no repair: {:?}",
        all_repair_rows(&planned)
    );
    let sections = check_event(&planned, "conformance");
    assert!(
        matches!(
            sections.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "a fix cannot repair the finding, so it is not fixable: {sections:?}"
    );
    let index = check_event(&planned, "index");
    assert!(
        matches!(index.kind, DoctorEventKind::Check { healthy: true, .. }),
        "no write is planned, so the freshness claim stands: {index:?}"
    );
    assert_eq!(index.lines, vec!["index: built".to_string()]);

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert!(
        check_event(&fixed, "conformance")
            .lines
            .iter()
            .any(|row| row.contains("could not backfill missing sections")),
        "the fix reports the section it cannot insert: {:?}",
        check_event(&fixed, "conformance").lines
    );
    assert_eq!(
        fs::read_to_string(&doc.path).unwrap(),
        body,
        "the fix wrote nothing"
    );
    assert!(
        !all_repair_rows(&fixed)
            .iter()
            .any(|row| row.starts_with("index: built")),
        "the fix does not rebuild an index no write can stale: {:?}",
        all_repair_rows(&fixed)
    );
    assert_eq!(
        check_event(&fixed, "index").lines,
        vec!["index: ok (fresh)".to_string()]
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The `slugs` counterpart of
/// `layout_doctor_fix_reports_a_finding_the_move_plan_cannot_express`:
/// `fixable` is the projection's verdict, never a literal. A candidate whose
/// destination is occupied cannot be landed, so diagnose and dry run both
/// decline to call it repairable; a free destination is reported repairable,
/// so a literal in either direction turns a row red.
#[test]
fn slugs_doctor_diagnose_fixable_is_the_projection_verdict() {
    let vault = init_vault("g2b-slugs-fixable");
    let open = vault.issues_dir().join("open");
    fs::create_dir_all(&open).unwrap();
    let id = "NASK-f1xab1";
    let source = open.join(format!("{id}.md"));
    write_titled_issue(&open, id, id, IssueStatus::Open, "First probe");
    write_titled_issue(
        &open,
        "NASK-f1xab1-first-probe",
        id,
        IssueStatus::Open,
        "First probe",
    );

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], false, false)).unwrap();
    assert!(!diagnose.healthy);
    let diagnosed = check_event(&diagnose, "slugs");
    assert!(
        matches!(
            diagnosed.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "the occupied destination is not repairable: {diagnosed:?}"
    );
    assert_eq!(diagnosed.lines.len(), 1, "{:?}", diagnosed.lines);
    assert!(
        diagnosed.lines[0].starts_with("[SLUG] ")
            && diagnosed.lines[0].contains(&source.display().to_string()),
        "the diagnose row is the plain finding: {:?}",
        diagnosed.lines
    );

    let planned = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], true, true)).unwrap();
    let planned_slugs = check_event(&planned, "slugs");
    assert!(
        matches!(
            planned_slugs.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "the dry run agrees the refusal is not repairable: {planned_slugs:?}"
    );

    // The positive direction: with the destination free the same geometry is
    // repairable, so the assertion above is not satisfied by a literal.
    fs::remove_file(open.join("NASK-f1xab1-first-probe.md")).unwrap();
    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Slugs], false, false)).unwrap();
    assert!(!diagnose.healthy);
    let diagnosed = check_event(&diagnose, "slugs");
    assert!(
        matches!(
            diagnosed.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "a free destination is repairable: {diagnosed:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Templated section names (T1): unresolved is not fixable and says why
// ---------------------------------------------------------------------------

fn write_templated_probe_config(vault: &Vault) {
    write_doc_sections_config(
        vault,
        "doc_types:\n  probe:\n    fields:\n      title:\n        kind: optional\n    sections:\n      - name: \"What {{ title }} is\"\n        kind: required",
    );
    let template = vault
        .root
        .join(".nask")
        .join("templates")
        .join("docs")
        .join("probe")
        .join("probe.md");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::write(
        &template,
        "---\ntitle: \"{{ title }}\"\ntype: probe\n---\n\n# {{ title }}\n\n## What {{ title }} is\n\n<what>\n",
    )
    .unwrap();
}

#[test]
fn doctor_unresolved_templated_section_is_not_fixable_and_states_reason() {
    let vault = init_vault("templated-unresolved");
    write_templated_probe_config(&vault);
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let doc_path = vault.docs_dir().join("probe.md");
    let body = "---\nid: NASK-prb001\ntype: probe\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Untitled\n\n## Random\n\ncontent\n";
    fs::write(&doc_path, body).unwrap();

    let areas = [DoctorArea::Sections];
    let diagnose = doctor_run(&vault, &area_options(&areas, false, false)).unwrap();
    let sections = check_event(&diagnose, "conformance");
    assert!(
        matches!(
            sections.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "unresolved declaration is not fixable: {sections:?}"
    );
    assert!(
        sections
            .lines
            .iter()
            .any(|row| row.contains("cannot be resolved") && row.contains("no title")),
        "states the resolution reason: {:?}",
        sections.lines
    );
    assert!(
        !sections
            .lines
            .iter()
            .any(|row| row.contains("template skeleton lacks them")),
        "reports the resolution reason instead: {:?}",
        sections.lines
    );

    // Dry run plans no backfill and agrees on fixable=false.
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(
        !all_repair_rows(&planned)
            .iter()
            .any(|row| row.starts_with("conformance: would backfill")),
        "no backfill repair planned: {:?}",
        all_repair_rows(&planned)
    );
    assert!(
        matches!(
            check_event(&planned, "conformance").kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            }
        ),
        "dry run agrees on fixable=false"
    );

    // Fix writes nothing and still states the reason.
    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        body,
        "the fix writes nothing"
    );
    let sections = check_event(&fixed, "conformance");
    assert!(
        sections
            .lines
            .iter()
            .any(|row| row.contains("cannot be resolved") && row.contains("no title")),
        "fix states the reason: {:?}",
        sections.lines
    );
    assert!(
        !sections
            .lines
            .iter()
            .any(|row| row.contains("template skeleton lacks them")),
        "never misreports as a skeleton gap: {:?}",
        sections.lines
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_backfills_resolvable_templated_section_with_concrete_heading() {
    let vault = init_vault("templated-backfill");
    write_templated_probe_config(&vault);
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let doc_path = vault.docs_dir().join("probe.md");
    let body = "---\nid: NASK-prb002\ntype: probe\ntitle: Acme\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Acme\n\nBody.\n";
    fs::write(&doc_path, body).unwrap();

    let areas = [DoctorArea::Sections];
    let planned = doctor_run(&vault, &area_options(&areas, true, true)).unwrap();
    assert!(
        all_repair_rows(&planned)
            .iter()
            .any(|row| row.starts_with("conformance: would backfill")),
        "dry run plans the backfill: {:?}",
        all_repair_rows(&planned)
    );
    assert!(
        matches!(
            check_event(&planned, "conformance").kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: true
            }
        ),
        "resolvable templated missing section is fixable"
    );

    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    let text = fs::read_to_string(&doc_path).unwrap();
    assert!(text.contains("## What Acme is"), "{text}");
    assert!(
        matches!(
            check_event(&fixed, "conformance").kind,
            DoctorEventKind::Check { healthy: true, .. }
        ),
        "the backfilled doc is conformant: {:?}",
        check_event(&fixed, "conformance")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_backfill_with_inline_code_title_is_idempotent() {
    let vault = init_vault("templated-inline-code");
    write_templated_probe_config(&vault);
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let doc_path = vault.docs_dir().join("probe.md");
    let body = "---\nid: NASK-prb003\ntype: probe\ntitle: \"Using `__init__` method\"\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Using `__init__` method\n\nBody.\n";
    fs::write(&doc_path, body).unwrap();

    let areas = [DoctorArea::Sections];
    let fixed = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    let once = fs::read_to_string(&doc_path).unwrap();
    assert!(
        once.contains("## What Using `__init__` method is"),
        "{once}"
    );
    assert!(
        matches!(
            check_event(&fixed, "conformance").kind,
            DoctorEventKind::Check { healthy: true, .. }
        ),
        "the inline-code heading satisfies the declaration: {:?}",
        check_event(&fixed, "conformance")
    );

    // A second fix run changes nothing.
    let second = doctor_run(&vault, &area_options(&areas, true, false)).unwrap();
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        once,
        "second fix writes nothing"
    );
    assert!(
        !all_repair_rows(&second)
            .iter()
            .any(|row| row.starts_with("conformance: backfilled")),
        "no duplicate heading inserted: {:?}",
        all_repair_rows(&second)
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_pairs_readme_template_and_reports_strict_clean() {
    let vault = init_vault("readme-paired");
    write_doc_sections_config(&vault, "conformance:\n  strict: true");
    doc::create_doc(&vault, "readme", "acme", None).unwrap();

    let areas = [DoctorArea::Templates, DoctorArea::Sections];
    let run = doctor_run(&vault, &area_options(&areas, false, false)).unwrap();

    let templates = check_event(&run, "templates");
    assert!(
        matches!(
            templates.kind,
            DoctorEventKind::Check {
                healthy: true,
                fixable: false
            }
        ),
        "readme manifest and template pair cleanly: {templates:?}"
    );
    assert!(
        !templates
            .lines
            .iter()
            .any(|row| row.contains("[TEMPLATE]") || row.contains("readme")),
        "no template pairing finding for readme: {:?}",
        templates.lines
    );

    let sections = check_event(&run, "conformance");
    assert!(
        matches!(sections.kind, DoctorEventKind::Check { healthy: true, .. }),
        "a strict readme doc created from the template is conformant: {sections:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Placement repair: misplaced typed documents move through the rename
// transaction; register types report and refuse.
// ---------------------------------------------------------------------------

fn write_text_file(path: &std::path::Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// A doc fixture with every required `doc` section, so the layout-only
/// fixtures stay independent of the section checks.
fn plain_doc_text(id: &str, doc_type: &str, title: &str, details: &str) -> String {
    format!(
        "---\nid: {id}\ntype: {doc_type}\ntitle: {title}\ncreated: 2026-01-01T00:00:00Z\n\
         updated: 2026-01-01T00:00:00Z\n---\n\n# {title}\n\n## Summary\n\ns\n\n\
         ## Context\n\nc\n\n## Details\n\n{details}\n\n## Related\n\n"
    )
}

fn adr_text(id: &str, number: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntype: adr\ntitle: {title}\nstatus: accepted\nadr: \"{number}\"\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # {number}: {title}\n\n## Context\n\nc\n"
    )
}

fn placement_findings_at_path(
    vault: &Vault,
    path: &std::path::Path,
) -> Vec<nask_core::lint::Finding> {
    use nask_core::lint::{
        BlockParserMode, LintInput, lint_context, lint_file, vault_markdown_rules,
    };
    let schema = doc::load_schema(vault).expect("schema");
    let rules = vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) = lint_context(vault).expect("context");
    let input = LintInput {
        vault,
        placement: nask_core::config::PlacementTable::load(vault),
        register: nask_core::target::RegisterSnapshot::load(vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().expect("sections config"),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: BlockParserMode::Heuristic,
    };
    lint_file(&input, path)
        .expect("lint file")
        .findings
        .into_iter()
        .filter(|finding| finding.rule == "PLACEMENT")
        .collect()
}

fn append_managed(vault: &Vault, block: &str) {
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str(block);
    fs::write(&nask_yaml, config).unwrap();
}

#[test]
fn doctor_layout_moves_a_misplaced_doc_with_inbound_links_and_is_idempotent() {
    let vault = init_vault("layout-doc-move");
    let misplaced = vault.docs_dir().join("misplaced.md");
    write_text_file(
        &misplaced,
        &plain_doc_text("NASK-mis001", "doc", "Misplaced", "details"),
    );
    let linker = vault.docs_dir().join("knowledge/linker.md");
    write_text_file(
        &linker,
        &plain_doc_text(
            "NASK-lnk001",
            "doc",
            "Linker",
            "See [Misplaced](../misplaced.md).",
        ),
    );

    // Diagnose: the candidate row names the document, its old path and the
    // destination; nothing moves.
    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Layout], false, false)).unwrap();
    let check = check_event(&diagnose, "layout");
    assert_eq!(
        check.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: true
        },
        "{check:?}"
    );
    assert!(
        check.lines.iter().any(|row| row
            == "[LAYOUT] docs/misplaced.md: a document of type doc belongs under \
                docs/knowledge/ — destination docs/knowledge/misplaced.md"),
        "the candidate row names both paths: {:?}",
        check.lines
    );
    assert!(misplaced.is_file(), "diagnose moves nothing");

    // Dry run: would move, writes nothing.
    let expected_destination = vault.docs_dir().join("knowledge/misplaced.md");
    let dry = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    assert_eq!(
        layout_move_rows(&dry),
        vec![format!(
            "layout: would move {} to {}",
            misplaced.display(),
            expected_destination.display()
        )]
    );
    assert!(
        misplaced.is_file() && !expected_destination.exists(),
        "dry run writes nothing"
    );
    assert_eq!(
        check_event(&dry, "layout").lines,
        vec!["layout: ok".to_string()],
        "the projection lands the move"
    );

    // Fix: the move lands, the inbound link is rewritten to its new relative
    // destination and no link dangles.
    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    assert_eq!(
        layout_move_rows(&fixed),
        vec![format!(
            "layout: moved {} to {}",
            misplaced.display(),
            expected_destination.display()
        )]
    );
    assert!(!misplaced.exists(), "the source is vacated");
    assert!(
        expected_destination.is_file(),
        "the document lands under its base"
    );
    let linker_text = fs::read_to_string(&linker).unwrap();
    assert!(
        linker_text.contains("[Misplaced](./misplaced.md)")
            && !linker_text.contains("../misplaced.md"),
        "the inbound link is rewritten to the new relative destination: {linker_text}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling().is_empty(),
        "zero dangling inbound links: {:?}",
        graph.dangling()
    );
    assert!(
        placement_findings_at_path(&vault, &expected_destination).is_empty(),
        "the moved document is placement-clean"
    );

    // Idempotence: a second run reports zero repairs and layout: ok.
    let again = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(again.healthy);
    assert_eq!(layout_move_rows(&again), Vec::<String>::new());
    assert_eq!(
        check_event(&again, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_moves_a_misplaced_adr_preserving_its_number() {
    let vault = init_vault("layout-adr-move");
    let misplaced = vault.docs_dir().join("engineering/ADR-0007-probe.md");
    write_text_file(&misplaced, &adr_text("NASK-adr007", "ADR-0007", "Probe"));
    let linker = vault.docs_dir().join("knowledge/linker.md");
    write_text_file(
        &linker,
        &plain_doc_text(
            "NASK-lnk002",
            "doc",
            "Linker",
            "See [ADR](../engineering/ADR-0007-probe.md).",
        ),
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    let landed = vault.docs_dir().join("adr/ADR-0007-probe.md");
    assert_eq!(
        layout_move_rows(&fixed),
        vec![format!(
            "layout: moved {} to {}",
            misplaced.display(),
            landed.display()
        )]
    );
    assert!(landed.is_file());
    assert!(!misplaced.exists(), "the misplaced source is gone");
    let landed_text = fs::read_to_string(&landed).unwrap();
    assert!(
        landed_text.contains("adr: \"ADR-0007\"") || landed_text.contains("adr: ADR-0007"),
        "the adr field is unchanged: {landed_text}"
    );
    assert_eq!(
        landed.file_name().unwrap().to_str().unwrap(),
        "ADR-0007-probe.md",
        "numbering is preserved"
    );
    let linker_text = fs::read_to_string(&linker).unwrap();
    assert!(
        linker_text.contains("](../adr/ADR-0007-probe.md)"),
        "the inbound link is rewritten: {linker_text}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.dangling(),
        Vec::new(),
        "no link dangles after the move"
    );
    assert!(
        placement_findings_at_path(&vault, &landed).is_empty(),
        "the moved ADR is placement-clean"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_reports_misplaced_register_types_and_never_moves_them() {
    let vault = init_vault("layout-register-refusal");
    let illegal_doc = vault.docs_dir().join("notes/CONTRIBUTING.md");
    write_text_file(
        &illegal_doc,
        "---\nid: NASK-reg001\ntype: contributing-guide\ntitle: Contributing\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Contributing\n",
    );
    let illegal_registered = vault.root.join("GUIDE.md");
    write_text_file(&illegal_registered, "# Guide\n");
    append_managed(&vault, "managed_paths:\n  GUIDE.md: contributing-guide\n");
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let config_before = fs::read(&nask_yaml).unwrap();

    for (label, fix, dry_run) in [
        ("diagnose", false, false),
        ("dry", true, true),
        ("fix", true, false),
    ] {
        let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], fix, dry_run)).unwrap();
        let check = check_event(&run, "layout");
        assert_eq!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            },
            "{label}: {check:?}"
        );
        assert!(
            layout_move_rows(&run).is_empty(),
            "{label}: a register type is never a move candidate: {:?}",
            layout_move_rows(&run)
        );
        let legal_phrase = ".github/CONTRIBUTING.md, CONTRIBUTING.md or docs/CONTRIBUTING.md";
        assert!(
            check
                .lines
                .iter()
                .any(|row| row.contains("[LAYOUT] docs/notes/CONTRIBUTING.md:")
                    && row.contains("contributing-guide")
                    && row.contains(legal_phrase)
                    && row.contains("no repair")),
            "{label}: the docs-tree refusal row names the legal set: {:?}",
            check.lines
        );
        assert!(
            check
                .lines
                .iter()
                .any(|row| row.contains("[LAYOUT] GUIDE.md:")
                    && row.contains("contributing-guide")
                    && row.contains(legal_phrase)
                    && row.contains("no repair")),
            "{label}: the registered refusal row names the legal set: {:?}",
            check.lines
        );
        assert!(
            illegal_doc.is_file() && illegal_registered.is_file(),
            "{label}: neither file moved"
        );
    }
    assert_eq!(
        fs::read(&nask_yaml).unwrap(),
        config_before,
        "the repair writes no register entry"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_accepts_every_legal_register_location() {
    let vault = init_vault("layout-register-legal");
    write_text_file(
        &vault.docs_dir().join("CONTRIBUTING.md"),
        "---\nid: NASK-reg002\ntype: contributing-guide\ntitle: Contributing\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Contributing\n",
    );
    // A type with no consumer-imposed location is never a row at any path.
    write_text_file(
        &vault.docs_dir().join("notes/advisory.md"),
        "---\nid: NASK-reg004\ntype: vulnerability-advisory\ntitle: Advisory\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Advisory\n",
    );
    write_text_file(&vault.root.join("AGENTS.md"), "# Agents\n");
    write_text_file(&vault.root.join(".github/SECURITY.md"), "# Security\n");
    write_text_file(&vault.root.join("CHANGELOG.md"), "# Changelog\n");
    append_managed(
        &vault,
        "managed_paths:\n  AGENTS.md: agents\n  .github/SECURITY.md: security-policy\n  \
         CHANGELOG.md: changelog\n",
    );
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let config_before = fs::read(&nask_yaml).unwrap();

    let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(run.healthy, "{:?}", run.events);
    assert_eq!(
        check_event(&run, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    assert_eq!(layout_move_rows(&run), Vec::<String>::new());
    assert_eq!(
        fs::read(&nask_yaml).unwrap(),
        config_before,
        "a legal register file is never touched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_reports_retired_bug_report_document_as_report_only_schema_finding() {
    let vault = init_vault("retired-bug-report-doctor");
    let path = vault.docs_dir().join("knowledge/crash.md");
    write_text_file(
        &path,
        "---\nid: NASK-bugr01\ntype: bug-report\ntitle: Crash\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Crash\n",
    );
    let bytes_before = fs::read(&path).unwrap();

    let run = doctor_run(&vault, &area_options(&[], false, false)).unwrap();
    assert!(!run.healthy, "the retired type stays unhealthy");
    let schema_docs = check_event(&run, "schema-docs");
    assert_eq!(
        schema_docs.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: false
        },
        "{schema_docs:?}"
    );
    let row = schema_docs
        .lines
        .iter()
        .find(|line| line.contains("crash.md"))
        .unwrap_or_else(|| panic!("schema-docs row naming the file: {:?}", schema_docs.lines));
    assert!(
        row.starts_with(&format!(
            "[SCHEMA] {}: not-a-nask-doc (schema error: ",
            path.display()
        )),
        "{row}"
    );
    assert!(
        row.contains("unknown doc type: bug-report (valid types:"),
        "{row}"
    );
    assert!(
        row.ends_with("; repair the frontmatter to satisfy the schema)"),
        "{row}"
    );
    let conformance = check_event(&run, "conformance");
    assert!(
        conformance
            .lines
            .iter()
            .all(|line| !line.contains("crash.md")),
        "the sections pass skips the unknown type: {:?}",
        conformance.lines
    );

    let fixed = doctor_run(&vault, &area_options(&[], true, false)).unwrap();
    assert!(
        !fixed.healthy,
        "doctor fix does not repair the retired type"
    );
    let schema_docs_after = check_event(&fixed, "schema-docs");
    assert_eq!(
        schema_docs_after.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: false
        },
        "{schema_docs_after:?}"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        bytes_before,
        "the file bytes stay unchanged after doctor fix"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_refuses_adr_identity_problems_and_continues_with_other_candidates() {
    let vault = init_vault("layout-adr-refusals");
    let valid = vault.docs_dir().join("engineering/ADR-0007-probe.md");
    write_text_file(&valid, &adr_text("NASK-adr007", "ADR-0007", "Probe"));
    let unmarked = vault.docs_dir().join("engineering/plain-adr.md");
    write_text_file(
        &unmarked,
        "---\nid: NASK-adr010\ntype: adr\ntitle: Plain\nstatus: accepted\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Plain\n\n## Context\n\nc\n",
    );
    let disagreement = vault.docs_dir().join("engineering/ADR-0008-conflict.md");
    write_text_file(
        &disagreement,
        &adr_text("NASK-adr008", "ADR-0009", "Conflict"),
    );
    let holder = vault.docs_dir().join("adr/ADR-0010-holder.md");
    write_text_file(&holder, &adr_text("NASK-adr020", "ADR-0010", "Holder"));
    let claimant = vault.docs_dir().join("engineering/ADR-0010-claim.md");
    write_text_file(&claimant, &adr_text("NASK-adr021", "ADR-0010", "Claim"));

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Layout], false, false)).unwrap();
    let check = check_event(&diagnose, "layout");
    assert_eq!(
        check.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: false
        },
        "{check:?}"
    );
    assert_eq!(check.lines.len(), 4, "{:?}", check.lines);

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(!fixed.healthy);
    let landed = vault.docs_dir().join("adr/ADR-0007-probe.md");
    assert_eq!(
        layout_move_rows(&fixed),
        vec![format!(
            "layout: moved {} to {}",
            valid.display(),
            landed.display()
        )],
        "the valid ADR still moves"
    );
    assert!(landed.is_file() && !valid.exists());
    for path in [&unmarked, &disagreement, &claimant] {
        assert!(path.is_file(), "{} stays unmoved", path.display());
    }
    let rows = check_event(&fixed, "layout").lines.clone();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("plain-adr.md")
            && row.contains("the document carries no ADR number")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("ADR-0008-conflict.md")
            && row.contains(
                "the document names ADR number ADR-0008 in its file name and ADR number \
                 ADR-0009"
            )),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("ADR-0010-claim.md")
            && row.contains(
                "the document claims ADR number ADR-0010, which docs/adr/ADR-0010-holder.md \
                 already holds"
            )),
        "{rows:?}"
    );
    for row in &rows {
        assert!(
            !row.contains("destination docs/engineering/"),
            "the source is never labelled a destination: {row}"
        );
        assert!(
            !row.contains("rename it again"),
            "the doctor row names no rename verb: {row}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The ADR body carries every required `adr` section, so a doctor
/// conformance run sees only the identity row.
const ADR_IDENTITY_BODY: &str = "\n# Plain decision\n\n\
### Context\n\nContext text.\n\n\
### Decision Drivers\n\nDriver text.\n\n\
### Considered Options\n\nOptions text.\n\n\
#### Option 1: Keep\n\nOption text.\n\n\
### Decision Outcome\n\nOutcome text.\n\n\
### Metadata notes\n\nNotes text.\n\n\
## Related\n\nRelated text.\n";

fn unnumbered_adr_text(id: &str, number: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntype: adr\ntitle: {title}\nstatus: accepted\nadr: \"{number}\"\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n{ADR_IDENTITY_BODY}"
    )
}

#[test]
fn doctor_reports_an_unnumbered_adr_as_a_report_only_conformance_row() {
    let vault = init_vault("doctor-adr-unnumbered");
    let path = vault.docs_dir().join("adr/plain-decision.md");
    write_text_file(
        &path,
        &unnumbered_adr_text("NASK-pln001", "ADR-0001", "Plain decision"),
    );
    let bytes_before = fs::read(&path).unwrap();

    let diagnose =
        doctor_run(&vault, &area_options(&[DoctorArea::Sections], false, false)).unwrap();
    assert!(!diagnose.healthy);
    let conformance = check_event(&diagnose, "conformance");
    assert_eq!(
        conformance.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: false
        },
        "{conformance:?}"
    );
    assert_eq!(conformance.lines.len(), 1, "{:?}", conformance.lines);
    let row = &conformance.lines[0];
    assert!(row.starts_with("[ADR-IDENTITY] "), "{row}");
    assert!(
        row.contains("docs/adr/plain-decision.md"),
        "the row names the file: {row}"
    );
    assert!(
        row.contains("nask doc rename"),
        "the row names the repair verb: {row}"
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Sections], true, false)).unwrap();
    assert!(
        !fixed.healthy,
        "the unnumbered row is report-only: {:?}",
        fixed.events
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        bytes_before,
        "doctor fix leaves the file unchanged"
    );
    let residual = check_event(&fixed, "conformance");
    assert_eq!(
        residual.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: false
        },
        "{residual:?}"
    );
    assert!(
        residual
            .lines
            .iter()
            .any(|row| row.contains("[ADR-IDENTITY]") && row.contains("plain-decision.md")),
        "{:?}",
        residual.lines
    );
    fs::remove_dir_all(&vault.root).ok();

    // A silent `conformance.adr_identity` suppresses the row.
    let silent = init_vault("doctor-adr-unnumbered-silent");
    let path = silent.docs_dir().join("adr/plain-decision.md");
    write_text_file(
        &path,
        &unnumbered_adr_text("NASK-pln002", "ADR-0001", "Plain decision"),
    );
    let config = silent.root.join(".nask/nask.yaml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("conformance:\n  adr_identity: silent\n");
    fs::write(&config, text).unwrap();
    let diagnose = doctor_run(
        &silent,
        &area_options(&[DoctorArea::Sections], false, false),
    )
    .unwrap();
    assert!(diagnose.healthy, "{:?}", diagnose.events);
    assert!(
        check_event(&diagnose, "conformance")
            .lines
            .iter()
            .all(|row| !row.contains("[ADR-IDENTITY]")),
        "{:?}",
        check_event(&diagnose, "conformance").lines
    );
    fs::remove_dir_all(&silent.root).ok();
}

#[test]
fn doctor_fix_keeps_the_unnumbered_adr_row_while_backfilling_missing_sections() {
    let vault = init_vault("doctor-adr-unnumbered-backfill");
    let path = vault.docs_dir().join("adr/plain-decision.md");
    write_text_file(
        &path,
        "---\nid: NASK-bkf001\ntype: adr\ntitle: Plain decision\nstatus: accepted\n\
         adr: \"ADR-0001\"\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n\
         ---\n\n# Plain decision\n\nNeeds its required sections backfilled.\n",
    );
    let before = fs::read_to_string(&path).unwrap();
    let assert_identity_row = |run: &nask_core::doctor::DoctorRun, label: &str| {
        assert!(
            !run.healthy,
            "{label}: the identity row stays residual: {:?}",
            run.events
        );
        let conformance = check_event(run, "conformance");
        assert_eq!(
            conformance.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            },
            "{label}: {conformance:?}"
        );
        assert!(
            conformance.lines.iter().any(|row| {
                row.starts_with("[ADR-IDENTITY] ")
                    && row.contains("docs/adr/plain-decision.md")
                    && row.contains("nask doc rename")
            }),
            "{label}: the identity row survives: {:?}",
            conformance.lines
        );
    };

    let dry = doctor_run(&vault, &area_options(&[DoctorArea::Sections], true, true)).unwrap();
    assert_identity_row(&dry, "dry-run");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the dry run writes nothing"
    );
    assert!(
        repair_rows(&dry, DoctorArea::Sections)
            .iter()
            .any(|row| row.starts_with("conformance: would backfill")),
        "{:?}",
        repair_rows(&dry, DoctorArea::Sections)
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Sections], true, false)).unwrap();
    assert_identity_row(&fixed, "fix");
    let after = fs::read_to_string(&path).unwrap();
    assert_ne!(after, before, "the missing sections were backfilled");
    assert!(after.contains("### Context"), "{after}");
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("plain-decision.md"),
        "the fix never renames the file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_refuses_an_occupied_doc_destination_with_the_existing_wording() {
    let vault = init_vault("layout-doc-occupied");
    let source = vault.docs_dir().join("misplaced.md");
    write_text_file(
        &source,
        &plain_doc_text("NASK-occ101", "doc", "Misplaced", "source body"),
    );
    let occupant = vault.docs_dir().join("knowledge/misplaced.md");
    write_text_file(
        &occupant,
        &plain_doc_text("NASK-occ102", "doc", "Occupant", "occupant body"),
    );
    let source_before = fs::read(&source).unwrap();
    let occupant_before = fs::read(&occupant).unwrap();

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Layout], false, false)).unwrap();
    let check = check_event(&diagnose, "layout");
    assert_eq!(
        check.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: false
        },
        "{check:?}"
    );
    assert!(
        check
            .lines
            .iter()
            .any(|row| row.contains("[LAYOUT] docs/misplaced.md:")
                && row.contains("destination docs/knowledge/misplaced.md")),
        "diagnose keeps the plain candidate row: {:?}",
        check.lines
    );

    let dry = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    assert!(
        layout_move_rows(&dry).is_empty(),
        "an occupied destination is not projected"
    );
    let dry_rows = check_event(&dry, "layout").lines.clone();
    assert!(
        dry_rows
            .iter()
            .any(|row| row.contains("[LAYOUT] docs/misplaced.md:")
                && row.contains(
                    "destination docs/knowledge/misplaced.md is occupied — nothing was moved. \
                 Decide which copy is authoritative, then re-run."
                )),
        "{dry_rows:?}"
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(!fixed.healthy);
    assert_eq!(layout_move_rows(&fixed), Vec::<String>::new());
    assert_eq!(
        check_event(&fixed, "layout").lines,
        dry_rows,
        "dry-run and fix residual rows agree"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(fs::read(&occupant).unwrap(), occupant_before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_reaches_the_fixpoint_across_a_chain_of_misplaced_docs() {
    let vault = init_vault("layout-doc-chain");
    let planner = vault.docs_dir().join("knowledge/misplaced.md");
    write_text_file(
        &planner,
        &plain_doc_text("NASK-chn001", "plan", "Misplaced", "planner"),
    );
    let doc_file = vault.docs_dir().join("misplaced.md");
    write_text_file(
        &doc_file,
        &plain_doc_text("NASK-chn002", "doc", "Misplaced", "doc"),
    );
    let planner_destination = vault.docs_dir().join("planning/misplaced.md");
    let doc_destination = vault.docs_dir().join("knowledge/misplaced.md");

    let dry = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    let mut dry_moves = layout_move_rows(&dry);
    dry_moves.sort();
    let mut expected = vec![
        format!(
            "layout: would move {} to {}",
            planner.display(),
            planner_destination.display()
        ),
        format!(
            "layout: would move {} to {}",
            doc_file.display(),
            doc_destination.display()
        ),
    ];
    expected.sort();
    assert_eq!(dry_moves, expected, "the projection resolves the chain");
    assert!(
        planner.is_file() && doc_file.is_file(),
        "dry run writes nothing"
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    let mut fixed_moves = layout_move_rows(&fixed);
    fixed_moves.sort();
    for row in &mut expected {
        *row = row.replace("would move", "moved");
    }
    assert_eq!(fixed_moves, expected);
    assert!(planner_destination.is_file() && doc_destination.is_file());
    assert!(!doc_file.exists(), "the misplaced doc source is vacated");
    assert!(
        fs::read_to_string(&planner_destination)
            .unwrap()
            .contains("NASK-chn001"),
        "the planner document landed under its base"
    );
    assert!(
        fs::read_to_string(&doc_destination)
            .unwrap()
            .contains("NASK-chn002"),
        "the doc landed at the vacated planner path"
    );

    let again = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(again.healthy);
    assert_eq!(layout_move_rows(&again), Vec::<String>::new());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_layout_placement_follows_the_configured_docs_root() {
    let dir = temp_dir("layout-configured-root");
    let _seeded = Vault::init(&dir, "NASK").unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let misplaced = vault.docs_dir().join("misplaced.md");
    write_text_file(
        &misplaced,
        &plain_doc_text("NASK-cfg001", "doc", "Misplaced", "d"),
    );
    let illegal = vault.docs_dir().join("notes/CONTRIBUTING.md");
    write_text_file(
        &illegal,
        "---\nid: NASK-cfg002\ntype: contributing-guide\ntitle: Contributing\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Contributing\n",
    );

    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    let landed = vault.docs_dir().join("knowledge/misplaced.md");
    assert_eq!(
        layout_move_rows(&fixed),
        vec![format!(
            "layout: moved {} to {}",
            misplaced.display(),
            landed.display()
        )]
    );
    assert!(landed.is_file() && !misplaced.exists());
    let rows = check_event(&fixed, "layout").lines.clone();
    assert!(
        rows.iter()
            .any(|row| row.contains("[LAYOUT] notes/notes/CONTRIBUTING.md:")
                && row
                    .contains(".github/CONTRIBUTING.md, CONTRIBUTING.md or notes/CONTRIBUTING.md")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("docs/CONTRIBUTING.md")),
        "the default literal must not leak: {rows:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A docs root that is an in-vault symlink (`docs -> storage`) is a
/// supported layout: the repair reports and projects the walked `docs/...`
/// graph address while moving through the rename transaction, resolves a
/// vacating chain, rewrites inbound links, and is idempotent.
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end fixture walked through diagnose, dry run, fix, link check, and idempotence"
)]
#[cfg(unix)]
#[test]
fn doctor_layout_repairs_a_symlinked_docs_root_with_a_chain() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("layout-symlink-root");
    let storage = vault.root.join("storage");
    if fs::symlink_metadata(vault.docs_dir()).is_ok() {
        fs::rename(vault.docs_dir(), &storage).unwrap();
    } else {
        fs::create_dir_all(&storage).unwrap();
    }
    symlink(&storage, vault.docs_dir()).unwrap();

    // Chain: `docs/knowledge/misplaced.md` is a `plan` (belongs under
    // planning) and `docs/misplaced.md` is a `doc` (belongs under
    // knowledge, the path the planner vacates).
    let planner = vault.docs_dir().join("knowledge/misplaced.md");
    write_text_file(
        &planner,
        &plain_doc_text("NASK-sln001", "plan", "Planner", "planner details"),
    );
    let doc_file = vault.docs_dir().join("misplaced.md");
    write_text_file(
        &doc_file,
        &plain_doc_text("NASK-sln002", "doc", "Misplaced", "doc details"),
    );
    let linker = vault.docs_dir().join("knowledge/linker.md");
    write_text_file(
        &linker,
        &plain_doc_text(
            "NASK-sln003",
            "doc",
            "Linker",
            "See [Misplaced](../misplaced.md).",
        ),
    );
    let planner_destination = vault.docs_dir().join("planning/misplaced.md");
    let doc_destination = vault.docs_dir().join("knowledge/misplaced.md");

    // Diagnose: walked candidate rows, no resolved storage spelling.
    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Layout], false, false)).unwrap();
    let check = check_event(&diagnose, "layout");
    assert_eq!(
        check.kind,
        DoctorEventKind::Check {
            healthy: false,
            fixable: true
        },
        "{check:?}"
    );
    assert_eq!(check.lines.len(), 2, "{:?}", check.lines);
    assert!(
        check.lines.iter().all(|row| !row.contains("storage")),
        "no resolved storage spelling leaks into the rows: {:?}",
        check.lines
    );
    assert!(
        check.lines.iter().any(|row| row
            == "[LAYOUT] docs/knowledge/misplaced.md: a document of type plan belongs under \
                docs/planning/ — destination docs/planning/misplaced.md"),
        "{:?}",
        check.lines
    );
    assert!(
        check.lines.iter().any(|row| row
            == "[LAYOUT] docs/misplaced.md: a document of type doc belongs under \
                docs/knowledge/ — destination docs/knowledge/misplaced.md"),
        "{:?}",
        check.lines
    );

    // Dry run: the chain resolves to walked destinations, nothing is written.
    let dry = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, true)).unwrap();
    let mut dry_moves = layout_move_rows(&dry);
    dry_moves.sort();
    let mut expected = vec![
        format!(
            "layout: would move {} to {}",
            planner.display(),
            planner_destination.display()
        ),
        format!(
            "layout: would move {} to {}",
            doc_file.display(),
            doc_destination.display()
        ),
    ];
    expected.sort();
    assert_eq!(dry_moves, expected, "the walked chain is projected");
    assert!(
        dry_moves.iter().all(|row| !row.contains("storage")),
        "{dry_moves:?}"
    );
    assert_eq!(
        check_event(&dry, "layout").lines,
        vec!["layout: ok".to_string()],
        "the projection lands both links of the chain"
    );
    assert!(
        doc_file.is_file() && planner.is_file(),
        "dry run writes nothing"
    );
    assert!(
        !planner_destination.exists(),
        "dry run creates no destination directory"
    );

    // Fix: both links land, the inbound link follows the doc, no link dangles.
    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(fixed.healthy, "{:?}", fixed.events);
    let mut fixed_moves = layout_move_rows(&fixed);
    fixed_moves.sort();
    let mut expected_moved: Vec<String> = expected
        .iter()
        .map(|row| row.replace("would move", "moved"))
        .collect();
    expected_moved.sort();
    assert_eq!(fixed_moves, expected_moved);
    assert_eq!(
        check_event(&fixed, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    assert!(
        planner_destination.is_file() && storage.join("planning/misplaced.md").is_file(),
        "the planner lands under planning through the symlinked docs root"
    );
    assert!(
        doc_destination.is_file() && storage.join("knowledge/misplaced.md").is_file(),
        "the doc lands under knowledge through the symlinked docs root"
    );
    assert!(
        fs::read_to_string(&planner_destination)
            .unwrap()
            .contains("NASK-sln001"),
        "the planner content landed at its destination"
    );
    assert!(
        fs::read_to_string(&doc_destination)
            .unwrap()
            .contains("NASK-sln002"),
        "the doc content landed at its destination"
    );
    assert!(!doc_file.exists(), "the misplaced doc source is vacated");
    let linker_text = fs::read_to_string(&linker).unwrap();
    assert!(
        linker_text.contains("[Misplaced](./misplaced.md)")
            && !linker_text.contains("../misplaced.md"),
        "the inbound link is rewritten to the new relative destination: {linker_text}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling().is_empty(),
        "no link dangles after the chain: {:?}",
        graph.dangling()
    );
    assert!(
        placement_findings_at_path(&vault, &planner_destination).is_empty()
            && placement_findings_at_path(&vault, &doc_destination).is_empty(),
        "both landed documents are placement-clean"
    );

    // Idempotence: a second run performs no move and reports layout: ok.
    let again = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert!(again.healthy);
    assert_eq!(layout_move_rows(&again), Vec::<String>::new());
    assert_eq!(
        check_event(&again, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The repair projection canonicalizes both sides of each pair: a vaccating
/// source spelled through a symlink aliases a destination spelled through
/// its resolved target, so the chain resolves in one fixpoint projection.
#[cfg(unix)]
#[test]
fn project_repair_plan_matches_a_vacated_source_to_an_aliased_destination() {
    use std::os::unix::fs::symlink;

    let dir = temp_dir("projection-alias");
    let storage = dir.join("storage");
    fs::create_dir_all(storage.join("knowledge")).unwrap();
    fs::write(storage.join("knowledge/misplaced.md"), "planner").unwrap();
    fs::write(storage.join("misplaced.md"), "doc").unwrap();
    symlink(&storage, dir.join("docs")).unwrap();

    let plan = vec![
        (
            dir.join("docs/knowledge/misplaced.md"),
            storage.join("planning/misplaced.md"),
        ),
        (
            dir.join("docs/misplaced.md"),
            storage.join("knowledge/misplaced.md"),
        ),
    ];
    let mut overlay = nask_core::issue::TreeOverlay::default();
    let projection = nask_core::issue::project_repair_plan(&plan, &mut overlay);
    assert_eq!(
        projection.movable, plan,
        "both links of the aliased chain resolve: {projection:?}"
    );
    assert!(projection.residual.is_empty(), "{projection:?}");
    assert!(
        !overlay.occupies(&dir.join("docs/misplaced.md")),
        "the vacated source is absent in the simulated tree"
    );
    assert!(
        overlay.occupies(&dir.join("docs/knowledge/misplaced.md")),
        "the landed doc occupies the vacated planner path"
    );
    assert!(
        overlay.occupies(&dir.join("docs/planning/misplaced.md")),
        "the planner destination is occupied in the simulated tree"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A full dry run projects the post-move doc path into the later checks, so
/// the report names the same paths the fix run leaves.
#[test]
fn doctor_full_dry_run_projects_later_areas_at_the_post_move_doc_path() {
    let vault = init_vault("dry-run-doc-path-parity");
    let created = doc::create_doc(&vault, "doc", "Misplaced", None).unwrap();
    let misplaced = vault.docs_dir().join("misplaced.md");
    let text = fs::read_to_string(&created.path).unwrap();
    let bumped = parse::set_frontmatter_key(&text, "updated", "2030-01-02T03:04:05Z").unwrap();
    fs::write(&misplaced, bumped).unwrap();
    fs::remove_file(&created.path).unwrap();

    let dry = doctor_run(&vault, &full_options(true, true)).unwrap();
    let dry_rows = check_event(&dry, "updated-history").lines.clone();
    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    let fixed_rows = check_event(&fixed, "updated-history").lines.clone();
    assert_eq!(
        dry_rows, fixed_rows,
        "the dry run projects the same later-area rows as the fix"
    );
    assert!(
        dry_rows
            .iter()
            .any(|row| row.contains("[PAIRING]") && row.contains("docs/knowledge/misplaced.md")),
        "the projected row names the post-move path: {dry_rows:?}"
    );
    assert!(
        dry_rows
            .iter()
            .all(|row| !row.contains("docs/misplaced.md")),
        "the pre-move path is never reported: {dry_rows:?}"
    );
    assert_eq!(
        layout_move_rows(&dry).len(),
        1,
        "the dry run planned the layout move: {:?}",
        layout_move_rows(&dry)
    );
    assert_eq!(
        layout_move_rows(&fixed).len(),
        1,
        "the fix landed the layout move: {:?}",
        layout_move_rows(&fixed)
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A root `CONTRIBUTING.md` beside `.github/CONTRIBUTING.md` is two legal
/// locations: the doctor layout area reports no row, offers no repair,
/// moves neither file, and stays healthy.
#[test]
fn doctor_layout_accepts_root_contributing_beside_github_contributing() {
    let vault = init_vault("layout-d8-root-contributing");
    let root_file = vault.root.join("CONTRIBUTING.md");
    write_text_file(&root_file, "# Contributing at the root\n");
    let github_file = vault.root.join(".github/CONTRIBUTING.md");
    write_text_file(&github_file, "# Contributing in .github\n");
    append_managed(
        &vault,
        "managed_paths:\n  CONTRIBUTING.md: contributing-guide\n  \
         .github/CONTRIBUTING.md: contributing-guide\n",
    );
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let config_before = fs::read(&nask_yaml).unwrap();
    let root_before = fs::read(&root_file).unwrap();
    let github_before = fs::read(&github_file).unwrap();

    for (label, fix) in [("diagnose", false), ("fix", true)] {
        let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], fix, false)).unwrap();
        assert!(
            run.healthy,
            "{label}: the legal pair is healthy: {:?}",
            run.events
        );
        assert_eq!(
            check_event(&run, "layout").lines,
            vec!["layout: ok".to_string()],
            "{label}: no row for the legal pair"
        );
        assert_eq!(layout_move_rows(&run), Vec::<String>::new());
    }
    assert_eq!(fs::read(&root_file).unwrap(), root_before);
    assert_eq!(fs::read(&github_file).unwrap(), github_before);
    assert_eq!(fs::read(&nask_yaml).unwrap(), config_before);
    fs::remove_dir_all(&vault.root).ok();
}

/// A conformant document at any depth beneath its base is never a candidate:
/// the repair preserves the sub-path and never flattens extra levels.
#[test]
fn doctor_layout_never_moves_a_conformant_grouped_doc() {
    let vault = init_vault("layout-deep-conformant");
    let deep_doc = vault.docs_dir().join("knowledge/team/deep/x.md");
    write_text_file(
        &deep_doc,
        &plain_doc_text("NASK-deep001", "doc", "Deep", "details"),
    );
    let deep_note = vault.docs_dir().join("research/team/deep/x.md");
    write_text_file(
        &deep_note,
        "---\nid: NASK-deep002\ntype: research-note\ntitle: Deep\ncategory: team\ndate: 2026-01-01\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Deep\n\n### Summary\n\ns\n",
    );
    let doc_before = fs::read(&deep_doc).unwrap();
    let note_before = fs::read(&deep_note).unwrap();

    let diagnose = doctor_run(&vault, &area_options(&[DoctorArea::Layout], false, false)).unwrap();
    assert_eq!(
        check_event(&diagnose, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    let fixed = doctor_run(&vault, &area_options(&[DoctorArea::Layout], true, false)).unwrap();
    assert_eq!(layout_move_rows(&fixed), Vec::<String>::new());
    assert_eq!(
        check_event(&fixed, "layout").lines,
        vec!["layout: ok".to_string()]
    );
    assert_eq!(fs::read(&deep_doc).unwrap(), doc_before);
    assert_eq!(fs::read(&deep_note).unwrap(), note_before);
    fs::remove_dir_all(&vault.root).ok();
}

/// A full dry run projects a layout-moved document into the sections
/// check: the missing-section finding and its would-backfill repair name
/// the post-move walked path, and the fix lands and backfills the same file.
#[test]
fn doctor_full_dry_run_projects_a_moved_doc_through_the_sections_check() {
    let vault = init_vault("dry-run-doc-sections-parity");
    let misplaced = vault.docs_dir().join("misplaced.md");
    write_text_file(
        &misplaced,
        "---\nid: NASK-sec001\ntype: doc\ntitle: Misplaced\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Misplaced\n\n## Summary\n\ns\n",
    );
    let landed = vault.docs_dir().join("knowledge/misplaced.md");

    let dry = doctor_run(&vault, &full_options(true, true)).unwrap();
    let dry_repairs = all_repair_rows(&dry);
    assert!(
        dry_repairs.iter().any(|row| row
            == &format!(
                "conformance: would backfill missing sections in {}",
                landed.display()
            )),
        "the projected repair names the post-move path: {dry_repairs:?}"
    );
    let dry_sections = check_event(&dry, "conformance");
    assert!(
        dry_sections
            .lines
            .iter()
            .any(|row| row.contains("[SECTIONS]") && row.contains(&landed.display().to_string())),
        "{:?}",
        dry_sections.lines
    );
    assert!(
        dry_sections
            .lines
            .iter()
            .all(|row| !row.contains("docs/misplaced.md")),
        "{:?}",
        dry_sections.lines
    );
    assert!(
        misplaced.is_file() && !landed.exists(),
        "dry run writes nothing"
    );

    let fixed = doctor_run(&vault, &full_options(true, false)).unwrap();
    assert_eq!(
        layout_move_rows(&fixed).len(),
        1,
        "{:?}",
        layout_move_rows(&fixed)
    );
    assert!(!misplaced.exists() && landed.is_file());
    let text = fs::read_to_string(&landed).unwrap();
    assert!(
        text.contains("## Context") && text.contains("## Details") && text.contains("## Related"),
        "the fix backfilled the landed file: {text}"
    );
    let fixed_sections = check_event(&fixed, "conformance");
    assert!(
        !fixed_sections.lines.is_empty()
            && fixed_sections
                .lines
                .iter()
                .all(|row| row.starts_with("[SECTIONS]")
                    && row.contains(&landed.display().to_string())),
        "the backfilled document reports only its empty inserted sections at the landed path: {:?}",
        fixed_sections.lines
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A scan refusal for a noun-phrase error keeps the error text verbatim:
/// the row names the source document and then states the refusal, never
/// handing the error a destination-directory subject.
#[test]
fn doctor_layout_refusal_row_keeps_an_invalid_category_error_verbatim() {
    let vault = init_vault("layout-refusal-invalid-category");
    let misplaced = vault.docs_dir().join("evil-note.md");
    write_text_file(
        &misplaced,
        concat!(
            "---\n",
            "id: NASK-cat001\ntype: research-note\ntitle: Evil\n",
            "category: \"../outside\"\n",
            "created: 2026-01-01T00:00:00Z\n",
            "updated: 2026-01-01T00:00:00Z\n",
            "---\n\n# Evil\n",
        ),
    );
    let expected = "[LAYOUT] docs/evil-note.md: a document of type research-note belongs \
                    under docs/research/ — no move: invalid category: ../outside";

    for (label, fix) in [("diagnose", false), ("fix", true)] {
        let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], fix, false)).unwrap();
        let check = check_event(&run, "layout");
        assert_eq!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            },
            "{label}: {check:?}"
        );
        assert_eq!(check.lines, vec![expected.to_string()], "{label}");
        assert!(
            check
                .lines
                .iter()
                .all(|row| !row.contains("the destination directory")),
            "{label}: no subject prefix on a noun-phrase error: {:?}",
            check.lines
        );
        assert!(
            misplaced.is_file(),
            "{label}: the refused document stays put"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A docs root resolving outside the vault is a config refusal stated
/// verbatim in the layout row — the document is named once, and the error's
/// own `config error:` wording carries the rest.
#[cfg(unix)]
#[test]
fn doctor_layout_refusal_row_keeps_an_external_docs_root_config_error_verbatim() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("layout-refusal-external-docs-root");
    let outside = temp_dir("layout-external-docs-root");
    fs::write(
        outside.join("doc.md"),
        plain_doc_text("NASK-ext001", "doc", "Outside", "outside body"),
    )
    .unwrap();
    if fs::symlink_metadata(vault.docs_dir()).is_ok() {
        fs::remove_dir_all(vault.docs_dir()).unwrap();
    }
    symlink(&outside, vault.docs_dir()).unwrap();
    let resolved_outside = fs::canonicalize(&outside).unwrap();
    let expected = format!(
        "[LAYOUT] docs/doc.md: a document of type doc belongs under docs/knowledge/ \
         — no move: config error: the docs root docs resolves outside the vault root \
         ({}): an external document store is not supported",
        resolved_outside.display()
    );

    for (label, fix) in [("diagnose", false), ("fix", true)] {
        let run = doctor_run(&vault, &area_options(&[DoctorArea::Layout], fix, false)).unwrap();
        let check = check_event(&run, "layout");
        assert_eq!(
            check.kind,
            DoctorEventKind::Check {
                healthy: false,
                fixable: false
            },
            "{label}: {check:?}"
        );
        assert_eq!(check.lines, vec![expected.clone()], "{label}");
        assert!(
            check
                .lines
                .iter()
                .all(|row| !row.contains("the destination directory")),
            "{label}: no subject prefix on a config error: {:?}",
            check.lines
        );
        assert!(
            outside.join("doc.md").is_file(),
            "{label}: the refused document stays put"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
}

#[test]
fn doctor_frontmatter_type_rejects_path_traversal_names() {
    let vault = init_vault("traversal-frontmatter-type");
    let doc = doc::create_doc(
        &vault,
        "doc",
        "Probe",
        Some("# Probe\n\n## Details\n\nTEMPLATE-PROSE-MARKER\n"),
    )
    .unwrap();
    let outside =
        nask_core::test_support::scratch_dir(format!("nask-doctor-outside-{}", std::process::id()));
    fs::write(
        outside.join("secret.md"),
        "# {{ title }}\n\n## Details\n\nTEMPLATE-PROSE-MARKER\n",
    )
    .unwrap();
    let secret_type = outside.join("secret").to_str().unwrap().to_string();
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config: serde_yaml::Mapping =
        serde_yaml::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    let manifest: serde_yaml::Value = serde_yaml::from_str(
        "fields: {}\nsections:\n  - name: Details\n    level: 2\n    kind: required\n",
    )
    .unwrap();
    let mut doc_types = serde_yaml::Mapping::new();
    doc_types.insert(Value::String(secret_type.clone()), manifest);
    config.insert(
        Value::String("doc_types".to_string()),
        Value::Mapping(doc_types),
    );
    fs::write(&config_path, serde_yaml::to_string(&config).unwrap()).unwrap();

    let text = fs::read_to_string(&doc.path).unwrap();
    let retyped = parse::set_frontmatter_key(&text, "type", secret_type).unwrap();
    fs::write(&doc.path, retyped).unwrap();
    let before = fs::read_to_string(&doc.path).unwrap();

    let outcome = normalize_doc_skeleton(&vault, &doc.path).unwrap();
    assert!(
        outcome.is_none(),
        "a path-like frontmatter type must not resolve a template: {outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(&doc.path).unwrap(),
        before,
        "the document must stay byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
}
