// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! BLOCKED-* lint-rule tests: hand-edited `blocked_by` / `blocks`
//! frontmatter is validated by lint — dependency cycles (with the path,
//! across the pair), orphans (unresolvable and deleted-target messages;
//! closed/archived targets resolve by design), and self-edges — with
//! conformance-configurable severities. Tool-written state (the add-time
//! guards already enforce every invariant) must stay lint-clean.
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

use std::fs;

use nask_core::issue;
use nask_core::lint::{
    BlockParserMode, FileReport, Finding, LintInput, Severity, lint_context, lint_file,
    vault_markdown_rules,
};
use nask_core::parse;
use nask_core::vault::Vault;
use serde_yaml::Value;

fn temp_vault(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-lint-deps-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    Vault::init(&temp_vault(name), "TEST").expect("init")
}

/// Close an issue through the canonical write path (compacts to the
/// archive) and return the archived record.
fn close_issue(vault: &Vault, mut issue: issue::Issue) -> issue::Issue {
    issue.close("done", "2026-08-08T00:00:00Z", false).unwrap();
    issue::write_issue(vault, &issue).unwrap();
    issue
}

/// Read an issue and return its version token.
fn issue_version(vault: &Vault, id: &str) -> String {
    issue::read_issue(vault, id).unwrap().version()
}

/// Lint every file under docs/ + issues/ of a vault (the CLI's default).
fn lint_vault(vault: &Vault) -> Vec<FileReport> {
    let schema = nask_core::schema::builtin_schema();
    let rules = vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) =
        lint_context(vault).expect("lint context");
    let input = LintInput {
        vault,
        placement: nask_core::config::PlacementTable::load(vault),
        register: nask_core::target::RegisterSnapshot::load(vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().expect("doc sections config"),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: BlockParserMode::Heuristic,
    };
    let mut reports = Vec::new();
    for path in nask_core::index::markdown_files(vault, &vault.docs_dir()).expect("docs") {
        reports.push(lint_file(&input, &path).expect("lint doc"));
    }
    for path in nask_core::index::markdown_files(vault, &vault.issues_dir()).expect("issues") {
        reports.push(lint_file(&input, &path).expect("lint issue"));
    }
    reports
}

/// All BLOCKED-* findings across every report.
fn blocked_findings(reports: &[FileReport]) -> Vec<&Finding> {
    reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule.starts_with("BLOCKED"))
        .collect()
}

/// Set a string-list frontmatter field on a file directly — the
/// hand-edit scenario the lint rules exist for.
fn set_list(path: &std::path::Path, key: &str, ids: &[&str]) {
    let text = fs::read_to_string(path).expect("read");
    let value = Value::Sequence(
        ids.iter()
            .map(|id| Value::String((*id).to_string()))
            .collect(),
    );
    let out = parse::set_frontmatter_key(&text, key, value).expect("set frontmatter key");
    fs::write(path, out).expect("write");
}

// ---------------------------------------------------------------------------
// Tool-written state stays lint-clean (the e2e guarantee)
// ---------------------------------------------------------------------------

#[test]
fn tool_written_dependency_edge_is_lint_clean() {
    let vault = init_vault("tool-clean");
    let blocked = issue::create_issue(&vault, "Blocked work", None).expect("blocked");
    let blocker = issue::create_issue(&vault, "Blocker", None).expect("blocker");
    nask_core::links::issue_deps_add(
        &vault,
        &blocked.id,
        &blocker.id,
        &issue_version(&vault, &blocked.id),
    )
    .expect("add edge");

    let reports = lint_vault(&vault);
    let findings = blocked_findings(&reports);
    assert!(
        findings.is_empty(),
        "tool-written dependency state must lint clean: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// BLOCKED-ORPHAN (unresolvable + deleted-target messages; closed targets
// resolve)
// ---------------------------------------------------------------------------

#[test]
fn orphan_blocked_by_target_is_flagged() {
    let vault = init_vault("orphan");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "blocked_by", &["TEST-NOPE"]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-ORPHAN")
        .collect();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert_eq!(orphans[0].severity, Severity::Error);
    assert!(
        orphans[0].message.contains("TEST-NOPE"),
        "{}",
        orphans[0].message
    );
    assert!(
        orphans[0].message.contains("does not resolve"),
        "{}",
        orphans[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn orphan_blocks_target_is_flagged() {
    let vault = init_vault("orphan-blocks");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "blocks", &["TEST-MISSING"]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-ORPHAN")
        .collect();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert!(
        orphans[0].message.contains("blocks") && orphans[0].message.contains("TEST-MISSING"),
        "names the field and the id: {}",
        orphans[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deleted_blocked_by_target_has_distinct_message() {
    let vault = init_vault("deleted");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    issue::delete_issue(&vault, &b.id).expect("delete b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "blocked_by", &[&b.id]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-ORPHAN")
        .collect();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert!(orphans[0].message.contains(&b.id), "{}", orphans[0].message);
    assert!(
        orphans[0].message.contains("deleted issue"),
        "distinct deleted message: {}",
        orphans[0].message
    );
    assert!(
        orphans[0].message.contains("trash.jsonl"),
        "names the trash archive: {}",
        orphans[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The closed-target-resolvable case: a closed issue compacted into the
/// archive stays a resolvable dependency target — no finding.
#[test]
fn closed_archived_target_resolves_with_no_finding() {
    let vault = init_vault("closed-target");
    let blocked = issue::create_issue(&vault, "Blocked work", None).expect("blocked");
    let blocker = close_issue(
        &vault,
        issue::create_issue(&vault, "Archived blocker", None).expect("blocker"),
    );
    let path = issue::find_issue_path(&vault, &blocked.id).expect("path");
    set_list(&path, "blocked_by", &[&blocker.id]);

    let reports = lint_vault(&vault);
    let findings = blocked_findings(&reports);
    assert!(
        findings.is_empty(),
        "a closed/archived target is resolvable by design: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// BLOCKED-SELF
// ---------------------------------------------------------------------------

#[test]
fn self_blocked_by_is_flagged() {
    let vault = init_vault("self");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "blocked_by", &[&a.id]);

    let reports = lint_vault(&vault);
    let selfs: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-SELF")
        .collect();
    assert_eq!(selfs.len(), 1, "{selfs:?}");
    assert_eq!(selfs[0].severity, Severity::Error);
    assert!(
        selfs[0].message.contains(&a.id) && selfs[0].message.contains("self"),
        "{}",
        selfs[0].message
    );
    assert!(
        blocked_findings(&reports)
            .iter()
            .all(|f| f.rule != "BLOCKED-CYCLE"),
        "a self-edge is the SELF rule's report, not a cycle"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn self_blocks_is_flagged() {
    let vault = init_vault("self-blocks");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "blocks", &[&a.id]);

    let reports = lint_vault(&vault);
    let selfs: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-SELF")
        .collect();
    assert_eq!(selfs.len(), 1, "{selfs:?}");
    assert!(
        selfs[0].message.contains("blocks"),
        "names the field: {}",
        selfs[0].message
    );
    assert!(
        selfs[0].message.contains("block itself"),
        "the blocks-side self-edge reads precisely: {}",
        selfs[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// BLOCKED-CYCLE (across the blocked_by/blocks pair)
// ---------------------------------------------------------------------------

#[test]
fn dependency_cycle_is_flagged_once_with_the_path() {
    let vault = init_vault("cycle");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    let pb = issue::find_issue_path(&vault, &b.id).expect("path b");
    set_list(&pa, "blocked_by", &[&b.id]);
    set_list(&pb, "blocked_by", &[&a.id]);

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-CYCLE")
        .collect();
    assert_eq!(cycles.len(), 1, "one cycle, reported once: {cycles:?}");
    assert_eq!(cycles[0].severity, Severity::Error);
    // Reported on the lexicographically smaller id's file; the message
    // carries the full cycle path.
    let (min, max) = if a.id < b.id {
        (&a.id, &b.id)
    } else {
        (&b.id, &a.id)
    };
    let report = reports
        .iter()
        .find(|r| {
            let stem = std::path::Path::new(&r.path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            stem == *min || stem.starts_with(&format!("{min}-"))
        })
        .expect("min node report");
    assert!(
        report.findings.iter().any(|f| f.rule == "BLOCKED-CYCLE"),
        "cycle reported on the minimal node's file: {:?}",
        report.findings
    );
    assert!(
        cycles[0]
            .message
            .contains(&format!("{min} -> {max} -> {min}")),
        "path in message: {}",
        cycles[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn cycle_expressed_via_blocks_field_is_detected() {
    let vault = init_vault("cycle-blocks");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    let pb = issue::find_issue_path(&vault, &b.id).expect("path b");
    // Both nodes declare they block the other — a cycle through the
    // `blocks` field alone.
    set_list(&pa, "blocks", &[&b.id]);
    set_list(&pb, "blocks", &[&a.id]);

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-CYCLE")
        .collect();
    assert_eq!(
        cycles.len(),
        1,
        "the pair's blocks direction is walked too: {cycles:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn three_node_cycle_is_flagged_once() {
    let vault = init_vault("cycle3");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let c = issue::create_issue(&vault, "Gamma", None).expect("c");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    let pb = issue::find_issue_path(&vault, &b.id).expect("path b");
    let pc = issue::find_issue_path(&vault, &c.id).expect("path c");
    set_list(&pa, "blocked_by", &[&b.id]);
    set_list(&pb, "blocked_by", &[&c.id]);
    set_list(&pc, "blocked_by", &[&a.id]);

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-CYCLE")
        .collect();
    assert_eq!(cycles.len(), 1, "one cycle reported once: {cycles:?}");
    let min = [&a.id, &b.id, &c.id].into_iter().min().expect("min id");
    assert!(
        cycles[0]
            .message
            .starts_with(&format!("dependency cycle: {min} ->")),
        "path starts at the minimal node: {}",
        cycles[0].message
    );
    assert!(
        cycles[0].message.ends_with(&format!("-> {min}")),
        "path returns to the minimal node: {}",
        cycles[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Conformance severity overrides (error | warn | silent)
// ---------------------------------------------------------------------------

#[test]
fn severity_overrides_apply_per_rule() {
    let vault = init_vault("severity");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    let pb = issue::find_issue_path(&vault, &b.id).expect("path b");
    set_list(&pa, "blocked_by", &[&b.id]);
    set_list(&pb, "blocked_by", &[&a.id]);

    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).expect("nask.yaml");
    config.push_str("\nconformance:\n  blocked_cycle: warn\n  blocked_orphan: silent\n");
    fs::write(&nask_yaml, config).expect("write nask.yaml");

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-CYCLE")
        .collect();
    assert_eq!(cycles.len(), 1, "{cycles:?}");
    assert_eq!(
        cycles[0].severity,
        Severity::Warning,
        "blocked_cycle: warn must downgrade the finding"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn silent_severity_suppresses_the_rule() {
    let vault = init_vault("silent");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "blocked_by", &["TEST-NOPE"]);

    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).expect("nask.yaml");
    config.push_str("\nconformance:\n  blocked_orphan: silent\n");
    fs::write(&nask_yaml, config).expect("write nask.yaml");

    let reports = lint_vault(&vault);
    assert!(
        blocked_findings(&reports).is_empty(),
        "silent must suppress BLOCKED-ORPHAN: {:?}",
        blocked_findings(&reports)
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Doc entities carry the same rules
// ---------------------------------------------------------------------------

#[test]
fn doc_carried_orphan_edge_is_linted() {
    let vault = init_vault("doc-orphan");
    let d = nask_core::doc::create_doc(&vault, "doc", "Carrier doc", None).expect("doc");
    set_list(&d.path, "blocked_by", &["TEST-MISSING"]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = blocked_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "BLOCKED-ORPHAN")
        .collect();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    fs::remove_dir_all(&vault.root).ok();
}
