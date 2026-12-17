// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! SUPERSEDE lint-rule tests: hand-edited `supersedes` /
//! `superseded_by` / `related_issues` frontmatter is validated by lint —
//! cycles (with the path), orphans (unresolvable and deleted-target
//! messages), self-links, `supersedes/superseded_by` asymmetry, and ADR
//! monotonicity — with conformance-configurable severities. Tool-written
//! state (the add-time guards already enforce every invariant) must stay
//! lint-clean.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::needless_borrow,
    reason = "borrow style predates the lint; kept verbatim to minimize churn"
)]

use std::fs;

use nask_core::doc;
use nask_core::issue;
use nask_core::links;
use nask_core::lint::{
    BlockParserMode, FileReport, Finding, LintInput, Severity, lint_context, lint_file,
    vault_markdown_rules,
};
use nask_core::parse;
use nask_core::vault::Vault;

/// Read a doc and return its version token.
fn doc_version(vault: &Vault, id_or_path: &str) -> String {
    doc::read_doc(vault, id_or_path).unwrap().version()
}

/// Read an issue and return its version token.
fn issue_version(vault: &Vault, id: &str) -> String {
    issue::read_issue(vault, id).unwrap().version()
}
use serde_yaml::Value;

fn temp_vault(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-lint-link-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    Vault::init(&temp_vault(name), "TEST").expect("init")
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

/// All SUPERSEDE-* findings across every report.
fn supersede_findings(reports: &[FileReport]) -> Vec<&Finding> {
    reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule.starts_with("SUPERSEDE"))
        .collect()
}

/// Set a string-list frontmatter field on a file directly — the
/// hand-edit / `doc frontmatter set` scenario the lint rules exist for.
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
fn tool_written_supersedes_edge_is_lint_clean() {
    let vault = init_vault("tool-clean");
    let a = issue::create_issue(&vault, "Superseding issue", None).expect("a");
    let b = issue::create_issue(&vault, "Superseded issue", None).expect("b");
    links::issue_supersedes_add(&vault, &a.id, &b.id, &issue_version(&vault, &&a.id))
        .expect("add edge");
    // A doc edge too: the ADR doc supersedes a non-ADR doc.
    let d1 = doc::create_doc(&vault, "doc", "First doc", None).expect("d1");
    let d2 = doc::create_doc(&vault, "doc", "Second doc", None).expect("d2");
    let d1_id = d1.field_str("id").expect("d1 id");
    let d2_id = d2.field_str("id").expect("d2 id");
    links::doc_supersedes_add(&vault, &d1_id, &d2_id, &doc_version(&vault, &&d1_id))
        .expect("doc edge");

    let reports = lint_vault(&vault);
    let findings = supersede_findings(&reports);
    assert!(
        findings.is_empty(),
        "tool-written supersedes state must lint clean: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// SUPERSEDE-CYCLE
// ---------------------------------------------------------------------------

#[test]
fn supersedes_cycle_is_flagged_once_with_the_path() {
    let vault = init_vault("cycle");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    let pb = issue::find_issue_path(&vault, &b.id).expect("path b");
    set_list(&pa, "supersedes", &[&b.id]);
    set_list(&pb, "supersedes", &[&a.id]);

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-CYCLE")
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
        report.findings.iter().any(|f| f.rule == "SUPERSEDE-CYCLE"),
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
fn supersedes_cycle_among_three_entities_is_flagged_once() {
    let vault = init_vault("cycle3");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let c = issue::create_issue(&vault, "Gamma", None).expect("c");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    let pb = issue::find_issue_path(&vault, &b.id).expect("path b");
    let pc = issue::find_issue_path(&vault, &c.id).expect("path c");
    set_list(&pa, "supersedes", &[&b.id]);
    set_list(&pb, "supersedes", &[&c.id]);
    set_list(&pc, "supersedes", &[&a.id]);

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-CYCLE")
        .collect();
    assert_eq!(cycles.len(), 1, "one cycle reported once: {cycles:?}");
    let min = [&a.id, &b.id, &c.id].into_iter().min().expect("min id");
    assert!(
        cycles[0]
            .message
            .starts_with(&format!("supersedes cycle: {min} ->")),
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
// SUPERSEDE-ORPHAN (unresolvable + deleted-target messages)
// ---------------------------------------------------------------------------

#[test]
fn orphan_supersedes_target_is_flagged() {
    let vault = init_vault("orphan");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "supersedes", &["TEST-NOPE"]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-ORPHAN")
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
fn deleted_supersedes_target_has_distinct_message() {
    let vault = init_vault("deleted");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    issue::delete_issue(&vault, &b.id).expect("delete b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "supersedes", &[&b.id]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-ORPHAN")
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

/// The SUPERSEDE-ORPHAN deleted-target message names the CONFIGURED
/// trash archive — a custom `paths.issues` layout must not print the
/// default `issues/.archive/trash.jsonl` literal.
#[test]
fn deleted_supersedes_target_message_uses_configured_trash_archive() {
    let dir = temp_vault("deleted-custom");
    let _seeded = Vault::init(&dir, "TEST").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    issue::delete_issue(&vault, &b.id).expect("delete b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "supersedes", &[&b.id]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-ORPHAN")
        .collect();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert!(
        orphans[0].message.contains("board/.archive/trash.jsonl"),
        "the configured trash archive is named: {}",
        orphans[0].message
    );
    assert!(
        !orphans[0].message.contains("issues/.archive/trash.jsonl"),
        "the default literal must not leak: {}",
        orphans[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_issues_orphan_is_flagged() {
    let vault = init_vault("rel-orphan");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "related_issues", &["TEST-MISSING"]);

    let reports = lint_vault(&vault);
    let orphans: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-ORPHAN")
        .collect();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert!(
        orphans[0].message.contains("related_issues"),
        "names the field: {}",
        orphans[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// SUPERSEDE-SELF
// ---------------------------------------------------------------------------

#[test]
fn self_supersedes_is_flagged() {
    let vault = init_vault("self");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "supersedes", &[&a.id]);

    let reports = lint_vault(&vault);
    let selfs: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-SELF")
        .collect();
    assert_eq!(selfs.len(), 1, "{selfs:?}");
    assert_eq!(selfs[0].severity, Severity::Error);
    assert!(
        selfs[0].message.contains(&a.id) && selfs[0].message.contains("self"),
        "{}",
        selfs[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// SUPERSEDE-SYMMETRY (warn by default)
// ---------------------------------------------------------------------------

#[test]
fn asymmetric_supersede_pair_is_a_warning() {
    let vault = init_vault("asym");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    // A.supersedes:[B] without B.superseded_by:[A].
    set_list(&pa, "supersedes", &[&b.id]);

    let reports = lint_vault(&vault);
    let asym: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-SYMMETRY")
        .collect();
    assert_eq!(asym.len(), 1, "{asym:?}");
    assert_eq!(asym[0].severity, Severity::Warning);
    assert!(
        asym[0].message.contains(&a.id) && asym[0].message.contains(&b.id),
        "{}",
        asym[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn asymmetric_superseded_by_pair_is_a_warning() {
    let vault = init_vault("asym-by");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let b = issue::create_issue(&vault, "Beta", None).expect("b");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    // A.superseded_by:[B] without B.supersedes:[A].
    set_list(&pa, "superseded_by", &[&b.id]);

    let reports = lint_vault(&vault);
    let asym: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-SYMMETRY")
        .collect();
    assert_eq!(asym.len(), 1, "{asym:?}");
    assert_eq!(asym[0].severity, Severity::Warning);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// SUPERSEDE-ADR (ADR docs only; higher number must supersede)
// ---------------------------------------------------------------------------

#[test]
fn adr_monotonicity_violation_is_flagged() {
    let vault = init_vault("adr");
    let adr_one = doc::create_doc(&vault, "adr", "ADR One", None).expect("adr 1");
    let adr_two = doc::create_doc(&vault, "adr", "ADR Two", None).expect("adr 2");
    let two_id = adr_two.field_str("id").expect("two id");
    let one_adr = adr_one.field_str("adr").expect("one adr number");
    let two_adr = adr_two.field_str("adr").expect("two adr number");
    // The lower-numbered ADR supersedes the higher one — a violation.
    set_list(&adr_one.path, "supersedes", &[&two_id]);

    let reports = lint_vault(&vault);
    let adrs: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-ADR")
        .collect();
    assert_eq!(adrs.len(), 1, "{adrs:?}");
    assert_eq!(adrs[0].severity, Severity::Error);
    assert!(
        adrs[0].message.contains(&one_adr) && adrs[0].message.contains(&two_adr),
        "{}",
        adrs[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn adr_monotonic_direction_is_not_flagged() {
    let vault = init_vault("adr-ok");
    let adr_one = doc::create_doc(&vault, "adr", "ADR One", None).expect("adr 1");
    let adr_two = doc::create_doc(&vault, "adr", "ADR Two", None).expect("adr 2");
    let one_id = adr_one.field_str("id").expect("one id");
    // The higher-numbered ADR supersedes the lower one — fine.
    set_list(&adr_two.path, "supersedes", &[&one_id]);

    let reports = lint_vault(&vault);
    assert!(
        supersede_findings(&reports)
            .iter()
            .all(|f| f.rule != "SUPERSEDE-ADR"),
        "{:?}",
        supersede_findings(&reports)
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
    set_list(&pa, "supersedes", &[&b.id]);
    set_list(&pb, "supersedes", &[&a.id]);

    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).expect("nask.yaml");
    config.push_str(
        "\nconformance:\n  supersede_cycle: warn\n  supersede_orphan: silent\n  supersede_symmetry: silent\n",
    );
    fs::write(&nask_yaml, config).expect("write nask.yaml");

    let reports = lint_vault(&vault);
    let cycles: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-CYCLE")
        .collect();
    assert_eq!(cycles.len(), 1, "{cycles:?}");
    assert_eq!(
        cycles[0].severity,
        Severity::Warning,
        "supersede_cycle: warn must downgrade the finding"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn silent_severity_suppresses_the_rule() {
    let vault = init_vault("silent");
    let a = issue::create_issue(&vault, "Alpha", None).expect("a");
    let pa = issue::find_issue_path(&vault, &a.id).expect("path a");
    set_list(&pa, "supersedes", &["TEST-NOPE"]);

    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).expect("nask.yaml");
    config.push_str("\nconformance:\n  supersede_orphan: silent\n");
    fs::write(&nask_yaml, config).expect("write nask.yaml");

    let reports = lint_vault(&vault);
    assert!(
        supersede_findings(&reports).is_empty(),
        "silent must suppress SUPERSEDE-ORPHAN: {:?}",
        supersede_findings(&reports)
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Doc entities carry the same rules
// ---------------------------------------------------------------------------

#[test]
fn doc_supersedes_self_link_is_flagged() {
    let vault = init_vault("doc-self");
    let d = doc::create_doc(&vault, "doc", "Self doc", None).expect("doc");
    let d_id = d.field_str("id").expect("doc id");
    set_list(&d.path, "supersedes", &[&d_id]);

    let reports = lint_vault(&vault);
    let selfs: Vec<&Finding> = supersede_findings(&reports)
        .into_iter()
        .filter(|f| f.rule == "SUPERSEDE-SELF")
        .collect();
    assert_eq!(selfs.len(), 1, "{selfs:?}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// LINK-INTEGRITY rules: MARKDOWN-LINK + SELF-LINK
// ---------------------------------------------------------------------------

/// Create a vault with a `docs/` file to lint by path (the vault's docs
/// tree does not exist until a doc is created).
fn init_vault_docs(name: &str) -> Vault {
    let vault = init_vault(name);
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");
    vault
}

#[test]
fn unresolved_markdown_links_lint_with_location() {
    let vault = init_vault_docs("md-unresolved");
    fs::write(
        vault.root.join("docs").join("a.md"),
        "# A\n\nsee [gone](docs/missing.md) and [ext](https://example.io) here.\n",
    )
    .unwrap();
    let reports = lint_vault(&vault);
    let md_findings: Vec<&Finding> = reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule == "MARKDOWN-LINK")
        .collect();
    assert_eq!(
        md_findings.len(),
        1,
        "external urls are never vault links and are never flagged: {md_findings:?}"
    );
    let gone = md_findings[0];
    assert_eq!(gone.severity, Severity::Error);
    assert_eq!(
        (gone.line, gone.column),
        (3, 5),
        "source location: {gone:?}"
    );
    assert!(
        gone.message
            .contains("[gone](docs/missing.md) does not resolve"),
        "{gone:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_link_to_a_trashed_issue_names_the_trash_archive() {
    let vault = init_vault_docs("md-trash");
    let deleted = issue::create_issue(&vault, "Trash victim", None).expect("issue");
    issue::delete_issue(&vault, &deleted.id).expect("delete issue");
    fs::write(
        vault.root.join("docs").join("a.md"),
        format!("# A\n\n[ref]({}).\n", deleted.id),
    )
    .unwrap();
    let reports = lint_vault(&vault);
    let md_findings: Vec<&Finding> = reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule == "MARKDOWN-LINK")
        .collect();
    assert_eq!(md_findings.len(), 1);
    assert!(
        md_findings[0]
            .message
            .contains("references a deleted issue (in issues/.archive/trash.jsonl)"),
        "{md_findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn self_links_are_silent_by_default_and_wavable_by_config() {
    let vault = init_vault_docs("self-links");
    fs::write(
        vault.root.join("docs").join("c.md"),
        "---\nid: TEST-doc0003\n---\n\n# C\n\nself [[c]] and id-self [[TEST-doc0003]] \
and md [here](docs/c.md).\n",
    )
    .unwrap();

    // Default `link_self: silent`: the canonical vault shape keeps
    // `## Related` populated via the doc's own stem link, so the SELF-LINK
    // lint rule is opt-in. (The integrity READ report always identifies
    // self-links via its status — this is the LINT-side policy only.)
    let reports = lint_vault(&vault);
    let self_findings: Vec<&Finding> = reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule == "SELF-LINK")
        .collect();
    assert!(
        self_findings.is_empty(),
        "silent by default: {self_findings:?}"
    );

    // Opt-in warn: every self-link form flags with source location.
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "version: 1\nprefix: TEST\nconformance:\n  link_self: warn\n",
    )
    .unwrap();
    let reports = lint_vault(&vault);
    let self_findings: Vec<&Finding> = reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule == "SELF-LINK")
        .collect();
    assert_eq!(
        self_findings.len(),
        3,
        "all three link forms: {self_findings:?}"
    );
    assert!(
        self_findings
            .iter()
            .all(|finding| finding.severity == Severity::Warning),
        "warn severity: {self_findings:?}"
    );
    for finding in &self_findings {
        assert!(finding.message.contains("is a self-link"), "{finding:?}");
    }
    assert!(
        self_findings.iter().all(|finding| finding.line == 7),
        "source location: {self_findings:?}"
    );

    // Opt-in error: the same findings escalate.
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "version: 1\nprefix: TEST\nconformance:\n  link_self: error\n",
    )
    .unwrap();
    let reports = lint_vault(&vault);
    let self_findings: Vec<&Finding> = reports
        .iter()
        .flat_map(|report| report.findings.iter())
        .filter(|finding| finding.rule == "SELF-LINK")
        .collect();
    assert_eq!(self_findings.len(), 3);
    assert!(
        self_findings
            .iter()
            .all(|finding| finding.severity == Severity::Error),
        "error severity: {self_findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// MARKDOWN-LINK: strict source-relative form classification
// ---------------------------------------------------------------------------

/// A nested fixture vault for source-relative classification: the linted
/// file is `docs/research/tooling/source.md` (three levels deep, because
/// the vault-root form and the same-directory form are indistinguishable at
/// the vault root); `docs/other.md`, `docs/research/parent.md` and
/// `docs/research/tooling/sibling.md` exist as targets.
fn write_relative_source(vault: &Vault, links: &str) {
    let dir = vault.docs_dir().join("research/tooling");
    fs::create_dir_all(&dir).unwrap();
    for (path, id, title) in [
        ("other.md", "TEST-other1", "Other"),
        ("research/parent.md", "TEST-parent", "Parent"),
        ("research/tooling/sibling.md", "TEST-siblng", "Sibling"),
    ] {
        fs::write(
            vault.docs_dir().join(path),
            format!("---\nid: {id}\ntype: doc\ntitle: {title}\n---\n\n# {title}\n"),
        )
        .unwrap();
    }
    fs::write(
        dir.join("source.md"),
        format!("---\nid: TEST-source\ntype: doc\ntitle: Source\n---\n\n# Source\n\n{links}\n"),
    )
    .unwrap();
}

/// The findings of one rule on the fixture source file.
fn source_findings(vault: &Vault, rule: &str) -> Vec<Finding> {
    lint_vault(vault)
        .into_iter()
        .filter(|report| report.path.ends_with("tooling/source.md"))
        .flat_map(|report| report.findings)
        .filter(|finding| finding.rule == rule)
        .collect()
}

/// The out-of-vault predicate: a destination that is a scheme URL, a
/// fragment-only anchor, an absolute path, a non-`.md` path, escapes the
/// vault root, or lexically normalises outside the configured content
/// roots is NON-VAULT — skipped without a finding. The predicate is
/// explicit: `crates/x.md` is outside the content roots, so the link is
/// not a vault link.
/// Declare `key` as a `raw` register entry through the real config writer.
fn register_raw(vault: &Vault, key: &str) {
    nask_core::config_edit::set_managed_path(vault, key, "raw", &[]).expect("register entry");
}

/// The one classification both integrity surfaces read: a markdown link to
/// a registered file resolves on the graph and stays silent in lint; the
/// same destination without the register is a non-vault link on both — the
/// graph's dangling relation is empty where lint is silent, so the two
/// surfaces agree on which one it is.
#[test]
fn graph_and_lint_agree_on_a_registered_destination() {
    let vault = init_vault_docs("md-registered");
    write_relative_source(&vault, "[root](../../../README.md)");
    fs::write(vault.root.join("README.md"), "# Front door\n").unwrap();

    // Unregistered: out-of-root, so non-vault on both surfaces.
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert!(
        findings.is_empty(),
        "an unregistered out-of-root destination is non-vault and stays silent: {findings:?}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.dangling_links("docs/research/tooling/source.md"),
        Vec::<String>::new(),
        "the graph must not report a working repository link as dangling"
    );

    // Registered: the same destination resolves, and lint stays silent
    // because it is canonical now.
    register_raw(&vault, "README.md");
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert!(
        findings.is_empty(),
        "a source-relative destination to a registered file is canonical: {findings:?}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.dangling_links("docs/research/tooling/source.md"),
        Vec::<String>::new()
    );
    assert!(
        graph
            .forward_links("docs/research/tooling/source.md")
            .contains(&"README.md".to_string()),
        "the graph resolves the registered destination: {:?}",
        graph.forward_links("docs/research/tooling/source.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The shared-stem report: a wikilink whose stem names both a docs-tree
/// document and a registered document is a loud ambiguity naming both,
/// while a path-shaped markdown link to either file is unaffected.
#[test]
fn a_shared_stem_between_the_docs_tree_and_the_register_is_a_loud_ambiguity() {
    let vault = init_vault_docs("md-shared-stem");
    let guides = vault.docs_dir().join("guides");
    fs::create_dir_all(&guides).unwrap();
    fs::write(
        guides.join("README.md"),
        "---\nid: TEST-guide01\ntype: doc\ntitle: Guides readme\n---\n\n# Guides readme\n",
    )
    .unwrap();
    fs::write(vault.root.join("README.md"), "# Root readme\n").unwrap();
    register_raw(&vault, "README.md");
    write_relative_source(
        &vault,
        "See [[README]] and [root](../../../README.md) and [guides](../../guides/README.md).",
    );

    let ambiguity = source_findings(&vault, "AMBIGUOUS-WIKILINK");
    assert_eq!(ambiguity.len(), 1, "{ambiguity:?}");
    let message = &ambiguity[0].message;
    assert!(
        message.contains("README, docs/guides/README"),
        "the report names both candidates: {message}"
    );
    assert!(
        message.contains("none is bound"),
        "an ambiguous stem binds nothing, and the report says so: {message}"
    );
    let markdown = source_findings(&vault, "MARKDOWN-LINK");
    assert!(
        markdown.is_empty(),
        "a path-shaped markdown link is unaffected by the stem collision: {markdown:?}"
    );

    // The graph and the lint agree on the pair: the ambiguous wikilink is
    // unbound in the dangling relation, and the ambiguity rule names both
    // candidates.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .dangling_links("docs/research/tooling/source.md")
            .contains(&"README".to_string()),
        "the unbound wikilink is dangling: {:?}",
        graph.dangling_links("docs/research/tooling/source.md")
    );
    let wikilink = source_findings(&vault, "WIKILINK");
    assert!(
        wikilink
            .iter()
            .any(|finding| finding.message.contains("[[README]]")),
        "the wikilink rule reports the unbound target: {wikilink:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn out_of_vault_destination_is_silent_non_vault() {
    let vault = init_vault_docs("md-out-of-vault");
    write_relative_source(
        &vault,
        "[esc](../../../crates/x.md) [past-root](../../../../etc/x.md)",
    );
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert!(
        findings.is_empty(),
        "out-of-vault destinations are non-vault and stay silent: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_link_dead_form_errors_relative_to_the_source() {
    let vault = init_vault_docs("md-dead-form");
    write_relative_source(&vault, "[dead](missing.md)");
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].severity, Severity::Error);
    assert_eq!(
        findings[0].message,
        "[dead](missing.md) does not resolve relative to \
         docs/research/tooling/source.md (the link renders as plain text)"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_link_root_form_errors_with_the_corrected_relative_path() {
    let vault = init_vault_docs("md-legacy-root");
    write_relative_source(&vault, "[root](docs/other.md)");
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(
        findings[0].severity,
        Severity::Error,
        "a wrong-form destination fails like a dead one: {findings:?}"
    );
    assert_eq!(
        findings[0].message,
        "[root](docs/other.md) resolves only at the vault root; the canonical \
         source-relative form is \"../../other.md\""
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_link_stem_form_errors_with_the_corrected_relative_path() {
    let vault = init_vault_docs("md-legacy-stem");
    write_relative_source(&vault, "[stem](other.md)");
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].severity, Severity::Error);
    assert_eq!(
        findings[0].message,
        "[stem](other.md) resolves only by file stem; the canonical \
         source-relative form is \"../../other.md\""
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn markdown_link_canonical_external_and_anchor_forms_are_silent() {
    let vault = init_vault_docs("md-silent-forms");
    write_relative_source(
        &vault,
        "[dot](./sibling.md) [bare](sibling.md) [up](../parent.md#frag) \
         [ext](https://example.com/x.md) [anchor](#source) [txt](../notes.txt)",
    );
    let findings = source_findings(&vault, "MARKDOWN-LINK");
    assert!(
        findings.is_empty(),
        "canonical, external, anchor, and non-markdown destinations stay silent: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}
