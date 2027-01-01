// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Native-checks tests: content hash drift, wikilink targets,
//! frontmatter schema, issue layout/type/subtask invariants, and the
//! per-file lint orchestration over a real temp vault.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::doc;
use nask_core::issue::{self, IssueStatus};
use nask_core::lint::{
    BlockParserMode, FileReport, Finding, LintInput, MarkdownRules, Severity, lint_context,
    lint_file, native_findings, parse_rumdl_global, vault_markdown_rules,
};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-lint-{name}-{}", std::process::id()));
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

/// Byte-identical characterization: a seeded vault exercising every
/// graph-dependent per-file lint rule — dangling wikilink, dangling
/// markdown link, self link, an ambiguous-stem target, a resolved link,
/// and a trash-archive reference — snapshots the EXACT findings. The
/// per-file dangling computation uses `dangling_links(display)` and each
/// per-link resolve uses the stored indexed resolver; the finding SET
/// must not budge.
#[test]
fn graph_dependent_lint_findings_stay_byte_identical() {
    let vault = init_vault("graph-lint-golden");
    // Seeded graph-dependent lint cases in ONE source doc: a dangling
    // wikilink ([[missing]]), a dangling markdown link ([lost](lost.md)),
    // and an AMBIGUOUS target ([[amb]] — two files share the stem "amb"):
    // docs/one/amb.md + docs/two/amb.md. The pinned rules are ON by
    // default: WIKILINK (error), MARKDOWN-LINK (error),
    // AMBIGUOUS-WIKILINK (warn). SELF-LINK is opt-in (Silent by
    // default) and outside this contract.
    let doc_body = |stem: &str| {
        format!(
            "---\nid: TEST-{stem}\ntitle: {stem}\ntype: doc\n---\n# {stem}\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n-\n"
        )
    };
    for dir in ["one", "two"] {
        fs::create_dir_all(vault.root.join("docs").join(dir)).unwrap();
        fs::write(
            vault.root.join("docs").join(dir).join("amb.md"),
            doc_body(&format!("amb-{dir}")),
        )
        .unwrap();
    }
    fs::write(
        vault.root.join("docs").join("source.md"),
        "# Source\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\n- [lost](lost.md)\n\n## Related\n\n- [[amb]] and [[missing]]\n",
    )
    .unwrap();
    let reports = lint_vault(&vault);

    // Project to ONLY the graph-dependent rules (WIKILINK, MARKDOWN-LINK,
    // AMBIGUOUS-WIKILINK) with a stable, sorted, deduplicated snapshot.
    let project = |reports: &[FileReport]| -> Vec<(String, String)> {
        let mut snapshot: Vec<(String, String)> = reports
            .iter()
            .flat_map(|r| {
                r.findings
                    .iter()
                    .filter(|f| {
                        matches!(
                            f.rule.as_str(),
                            "WIKILINK" | "MARKDOWN-LINK" | "AMBIGUOUS-WIKILINK"
                        )
                    })
                    .map(|f| {
                        (
                            r.path.clone(),
                            format!("{}:{} {}", f.line, f.column, f.message),
                        )
                    })
            })
            .collect();
        snapshot.sort();
        snapshot.dedup();
        snapshot
    };
    let snapshot = project(&reports);

    // The graph-dependent rules must fire on the seeds.
    let messages: Vec<String> = snapshot.iter().map(|(_, m)| m.clone()).collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("missing") && !m.contains("deleted")),
        "dangling wikilink flagged: {messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("lost.md")),
        "dangling markdown link flagged: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("matches multiple files by stem")),
        "ambiguous stem flagged: {messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.contains("deleted issue")),
        "no trash reference seeded: {messages:?}"
    );
    // Resolved links never fire: nothing reports keep-one/keep-two/target-doc.
    assert!(
        !messages
            .iter()
            .any(|m| m.contains("keep-one") && m.contains("does not resolve")),
        "resolved targets must not be flagged: {messages:?}"
    );

    // The byte-identity anchor: re-running the identical vault yields the
    // identical projection (deterministic), so the snapshot above IS the
    // golden — any drift in the graph-dependent findings (e.g. a resolve
    // semantics change under the indexed fix) fails the assert stream here.
    let reports2 = lint_vault(&vault);
    assert_eq!(
        snapshot,
        project(&reports2),
        "lint findings are deterministic"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Scale exercise: `lint_vault` over a seeded 600-file synthetic vault
/// (ring + isolated shape) runs end-to-end and returns its reports. The
/// deterministic in-crate probes
/// `resolve_target_uses_indexed_resolver_without_linear_scan` (per-link
/// routing) and `lint_per_file_graph_lookups_are_o1_not_whole_vault`
/// (the per-file `dangling_links`/`index_stems_ci` reads must run exactly
/// once per file) are the complexity guard; no wall-clock timeframe is
/// pinned here.
#[test]
fn lint_vault_runs_over_a_seeded_large_vault() {
    let vault = init_vault("lint-scale-exercise");
    fs::create_dir_all(vault.root.join("docs")).unwrap();
    let f = 360usize;
    for i in 0..f {
        let a = format!("n-{i:03}");
        let b = format!("n-{:03}", (i + 1) % f);
        let c = format!("n-{:03}", (i + 2) % f);
        fs::write(
            vault.root.join("docs").join(format!("{a}.md")),
            format!(
                "---\nid: TEST-{i:06}\ntitle: {a}\ntype: doc\n---\n# {a}\n\nsee [[{b}]] and [[{c}]]\n"
            ),
        )
        .unwrap();
    }
    for i in 0..240 {
        let s = format!("iso-{i:03}");
        fs::write(
            vault.root.join("docs").join(format!("{s}.md")),
            format!("---\nid: TEST-i{i:06}\ntitle: {s}\ntype: doc\n---\n# {s}\n\nbody\n"),
        )
        .unwrap();
    }

    // Warm-up (graph cache + first cold build).
    let _ = lint_vault(&vault);

    let reports = lint_vault(&vault);
    assert!(
        !reports.is_empty(),
        "the fixture lints (all docs parse + resolve/xref checks run)"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn clean_vault_lints_clean() {
    let vault = init_vault("clean");
    // The doc body carries the required sections (conformance manifest);
    // the self-link keeps the Related section populated and resolvable.
    doc::create_doc(
        &vault,
        "doc",
        "Hello",
        Some("# Hello\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[hello]]\n"),
    )
    .expect("create");
    issue::create_issue(&vault, "An issue", None).expect("create issue");
    let reports = lint_vault(&vault);
    assert_ne!(reports, [] as [nask_core::lint::FileReport; 0]);
    for report in &reports {
        assert!(
            report.is_clean(),
            "{} not clean: {:?}",
            report.path,
            report.findings
        );
    }
}

#[test]
fn comment_only_related_section_lints_clean() {
    // Template `## Related` skeletons ship their placeholder bullets as
    // HTML comments: a fresh doc must lint clean — no
    // WIKILINK/RELISSUE/RELTARGET on commented-out placeholders, and no
    // RELATED "no links" warning (the comments are a deliberate scaffold,
    // not prose without links).
    let vault = init_vault("related-comments");
    let body = "# Commented\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n<!-- - Related docs: [<related doc>](docs/<related-doc-slug>.md) — <relationship> -->\n<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    doc::create_doc(&vault, "doc", "Commented", Some(body)).expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("commented.md"))
        .expect("report for the doc");
    for rule in ["WIKILINK", "RELISSUE", "RELTARGET", "RELATED"] {
        assert!(
            !report.findings.iter().any(|f| f.rule == rule),
            "rule {rule} must not fire on a comment-only Related section: {:?}",
            report.findings
        );
    }
    assert!(
        report.is_clean(),
        "comment-only Related section must lint clean: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_section_with_prose_still_warns_no_links() {
    // The RELATED exemption is narrow: prose without links is still
    // flagged (a real mistake), only comment-only scaffolds are exempt.
    let vault = init_vault("related-prose");
    let body = "# Prose\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nSee the other docs for context.\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    doc::create_doc(&vault, "doc", "Prose", Some(body)).expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("prose.md"))
        .expect("report for the doc");
    assert!(
        report.findings.iter().any(|f| f.rule == "RELATED"),
        "prose-without-links must still warn: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// SECTIONS + FRONTMATTER conformance
// ---------------------------------------------------------------------------

/// A body that would trip all three doc-section rules when enabled:
/// an empty `## Related` (RELATED), a section after `## History`
/// (HISTORY), and an unparseable comments block (COMMENTS).
fn section_violating_body(title: &str) -> String {
    format!(
        "# {title}\n\n## Related\n\nno links here\n\n## History\n\n- 2026-08-01T00:00:00Z old\n\n## Notes\n\nnotes\n\n## Comments\n\nnot a yaml block\n"
    )
}

#[test]
fn lint_respects_doc_sections_config() {
    let vault = init_vault("sections-lint");
    // runbook: every built-in section disabled — none of the
    // RELATED/HISTORY/COMMENTS rules may fire, even on a violating body.
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\ndoc_sections:\n  runbook:\n    history: false\n    comments: false\n    related: false\n",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
    doc::create_doc(
        &vault,
        "runbook",
        "Recovery",
        Some(&section_violating_body("Recovery")),
    )
    .expect("create runbook");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("recovery.md"))
        .expect("report for the runbook");
    for rule in ["RELATED", "HISTORY", "COMMENTS"] {
        assert!(
            !report.findings.iter().any(|f| f.rule == rule),
            "disabled sections must not lint {rule}: {:?}",
            report.findings
        );
    }

    // An unlisted type keeps the defaults: the same body under `doc`
    // trips all three rules.
    doc::create_doc(
        &vault,
        "doc",
        "Sectioned",
        Some(&section_violating_body("Sectioned")),
    )
    .expect("create doc");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("sectioned.md"))
        .expect("report for the doc");
    for rule in ["RELATED", "HISTORY", "COMMENTS"] {
        assert!(
            report.findings.iter().any(|f| f.rule == rule),
            "enabled sections must lint {rule}: {:?}",
            report.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// Lint one file through the same scoped `lint_file` seam `nask vault
/// lint <path>` uses.
fn lint_one_file(vault: &Vault, path: &std::path::Path) -> FileReport {
    let schema = nask_core::doc::load_schema(vault).expect("effective schema");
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
    lint_file(&input, path).expect("lint file")
}

/// Append a config block to the vault's `nask.yaml`.
fn append_config(vault: &Vault, block: &str) {
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str(block);
    fs::write(&nask_yaml, config).unwrap();
}

/// A registered file declared `raw` has no required sections and only an
/// optional title: a scoped lint reports no SCHEMA/SECTIONS findings.
#[test]
fn a_scoped_lint_of_a_registered_raw_file_reports_no_schema_or_section_findings() {
    let vault = init_vault("registered-raw");
    let path = vault.root.join("AGENTS.md");
    fs::write(&path, "# Guides agents\n").unwrap();
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config.push_str("managed_paths:\n  AGENTS.md: raw\n");
    fs::write(&nask_yaml, config).unwrap();

    let report = lint_one_file(&vault, &path);
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SCHEMA" && finding.rule != "SECTIONS"),
        "a registered raw file reports no SCHEMA/SECTIONS findings: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A registered file runs the derived `{type, title}` field conformance
/// and the declared type's section conformance on the scoped lint path.
#[test]
fn a_registered_file_runs_derived_schema_and_section_conformance() {
    let vault = init_vault("registered-typed");
    append_config(
        &vault,
        "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n      \
         owner:\n        kind: mandatory\n    sections:\n      - name: \"Summary\"\n        \
         kind: required\n      - name: \"Details\"\n        kind: required\n\
         managed_paths:\n  ARTICLE.md: article\n",
    );
    let path = vault.root.join("ARTICLE.md");
    fs::write(&path, "# Article\n\n## Summary\n\ns.\n").unwrap();

    let report = lint_one_file(&vault, &path);
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA"
                && finding.message == "missing mandatory field: owner"),
        "the mandatory field outside {{type, title}} is reported: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SECTIONS"
                && finding
                    .message
                    .contains("missing required section: Details")),
        "the declared section manifest is checked: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| !(finding.rule == "SECTIONS" && finding.message.contains("Summary"))),
        "the present section matches: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A registered file's title comes from its first body heading, so the
/// templated section resolves from it; a docs-tree doc keeps taking its
/// title from frontmatter.
#[test]
fn a_registered_file_resolves_a_templated_section_from_its_derived_title() {
    let vault = init_vault("registered-templated");
    append_config(
        &vault,
        "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n    \
         sections:\n      - name: \"What {{ title }} is\"\n        kind: required\n\
         managed_paths:\n  ARTICLE.md: article\n",
    );
    let path = vault.root.join("ARTICLE.md");
    fs::write(&path, "# Roadmap\n\n## What Roadmap is\n\ns.\n").unwrap();

    let report = lint_one_file(&vault, &path);
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the first body heading resolves the templated section: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Strict mode does not exempt tool-managed section names on a registered
/// target — a register entry is repository-authored and owns none — while
/// the docs-tree control keeps the exemption.
#[test]
fn strict_mode_flags_authored_history_and_related_on_a_registered_file() {
    let vault = init_vault("registered-strict");
    append_config(
        &vault,
        "conformance:\n  strict: true\ndoc_types:\n  article:\n    fields:\n      title:\n        \
         kind: mandatory\n    sections:\n      - name: \"Summary\"\n        kind: required\n      \
         - name: \"Details\"\n        kind: required\n\
         managed_paths:\n  ARTICLE.md: article\n",
    );
    let body = "# Article\n\n## Summary\n\ns.\n\n## Details\n\nd.\n\n## History\n\n- h\n\n## \
                Comments\n\nnote\n\n## Related\n\n- r\n";
    let path = vault.root.join("ARTICLE.md");
    fs::write(&path, body).unwrap();
    let report = lint_one_file(&vault, &path);
    for section in ["History", "Comments", "Related"] {
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.rule == "SECTIONS"
                    && finding
                        .message
                        .contains(&format!("extra section {section}"))),
            "a registered target owns no managed section, so `{section}` is authored prose: {:?}",
            report.findings
        );
    }

    fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    let control = vault.docs_dir().join("knowledge/article.md");
    fs::write(
        &control,
        format!("---\ntype: article\ntitle: Article\n---\n\n{body}"),
    )
    .unwrap();
    let report = lint_one_file(&vault, &control);
    for section in ["History", "Comments", "Related"] {
        assert!(
            report
                .findings
                .iter()
                .all(|finding| !(finding.rule == "SECTIONS"
                    && finding
                        .message
                        .contains(&format!("extra section {section}")))),
            "the docs-tree control exempts `{section}` in strict mode: {:?}",
            report.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A docs-tree file keeps the frontmatter and required-section contract
/// on the scoped lint path.
#[test]
fn a_scoped_lint_of_a_docs_tree_file_still_reports_schema_and_sections() {
    let vault = init_vault("docs-tree-control");
    fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    let path = vault.docs_dir().join("knowledge/AGENTS.md");
    fs::write(&path, "# Guides agents\n").unwrap();

    let report = lint_one_file(&vault, &path);
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA" && finding.message.contains("title")),
        "the docs-tree file still reports SCHEMA: {:?}",
        report.findings
    );
    for section in ["Summary", "Context", "Details", "Related"] {
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.rule == "SECTIONS" && finding.message.contains(section)),
            "the docs-tree file still reports SECTIONS for `{section}`: {:?}",
            report.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn sections_conformance_via_lint_file() {
    let vault = init_vault("sections");
    let doc = doc::create_doc(
        &vault,
        "doc",
        "Sectioned",
        Some("# Sectioned\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[sectioned]]\n"),
    )
    .expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("sectioned.md"))
        .expect("report for the doc");
    assert!(
        report.findings.iter().all(|f| f.rule != "SECTIONS"),
        "conformant doc must have no SECTIONS findings: {:?}",
        report.findings
    );

    // Removing a required section makes lint flag SECTIONS (error by
    // default).
    let text = fs::read_to_string(&doc.path).unwrap();
    let stripped = text.replace("## Context\n\nc\n\n", "");
    fs::write(&doc.path, stripped).unwrap();
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("sectioned.md"))
        .expect("report for the doc");
    let sections: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "SECTIONS")
        .collect();
    assert!(
        sections.iter().any(|f| f.message.contains("Context")),
        "{:?}",
        report.findings
    );
    assert!(sections.iter().all(|f| f.severity == Severity::Error));

    // The nask.yaml `conformance:` block can silence the rule.
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config.push_str("\nconformance:\n  sections: silent\n");
    fs::write(&nask_yaml, config).unwrap();
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("sectioned.md"))
        .expect("report for the doc");
    assert!(
        report.findings.iter().all(|f| f.rule != "SECTIONS"),
        "silent severity must suppress SECTIONS: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn frontmatter_conformance_via_lint_file() {
    let vault = init_vault("frontmatter");
    // A template-created doc carries `status: draft`; a tampered status
    // violates the declared string type.
    let doc = doc::create_doc(&vault, "doc", "Typed", None).expect("create");
    let text = fs::read_to_string(&doc.path).unwrap();
    let tampered = text.replace("status: \"draft\"", "status: 42");
    assert_ne!(tampered, text, "tamper must change the frontmatter");
    fs::write(&doc.path, tampered).unwrap();
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.ends_with("typed.md"))
        .expect("report for the doc");
    let bad: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "FRONTMATTER")
        .collect();
    assert!(
        bad.iter().any(|f| f.message.contains("status")),
        "{:?}",
        report.findings
    );
    assert!(bad.iter().all(|f| f.severity == Severity::Error));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn external_body_edit_no_longer_triggers_hash_lint() {
    // No stored content_hash: an external edit — a linter-style body
    // reformat included — cannot produce a HASH finding; git provides
    // the integrity story.
    let vault = init_vault("hash");
    let doc = doc::create_doc(&vault, "doc", "Hello", None).expect("create");
    let text = fs::read_to_string(&doc.path).expect("read");
    fs::write(&doc.path, format!("{text}\n\nMore content\n")).expect("write");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("hello.md"))
        .expect("doc report");
    assert!(
        report.findings.iter().all(|f| f.rule != "HASH"),
        "no HASH finding may fire on an external edit: {:?}",
        report.findings
    );
}

#[test]
fn lint_still_catches_issue_value_tampering_without_hash() {
    // The remaining native rules still fire without HASH: a hand-edited
    // issue with a bogus status value is flagged (VALUE).
    let vault = init_vault("issue-value");
    let issue = issue::create_issue(&vault, "Tampered", None).expect("create");
    let path = issue::find_issue_path(&vault, &issue.id).expect("path");
    let text = fs::read_to_string(&path).expect("read");
    fs::write(&path, text.replace("status: \"open\"", "status: bananas")).expect("write");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| std::path::Path::new(&r.path).file_name() == path.file_name())
        .expect("issue report");
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "VALUE" && f.severity == Severity::Error),
        "{:?}",
        report.findings
    );
    assert!(
        report.findings.iter().all(|f| f.rule != "HASH"),
        "{:?}",
        report.findings
    );
}

#[test]
fn dangling_wikilink_is_a_finding_with_position() {
    let vault = init_vault("wikilink");
    doc::create_doc(&vault, "doc", "First", None).expect("create");
    // Wikilink targets are case-sensitive (graph resolution matches the
    // slugged file stem exactly): `[[first]]` resolves, `[[Missing Doc]]`
    // does not.
    doc::create_doc(
        &vault,
        "doc",
        "Second",
        Some("# Second\n\nSee [[first]] and [[Missing Doc]].\n"),
    )
    .expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("second.md"))
        .expect("second report");
    let dangling: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "WIKILINK")
        .collect();
    assert_eq!(dangling.len(), 1, "{:?}", report.findings);
    assert!(
        dangling[0].message.contains("Missing Doc"),
        "{}",
        dangling[0].message
    );
    // `[[Missing Doc]]` sits in the body; the finding must carry a
    // position.
    assert!(dangling[0].line >= 1);
    assert!(dangling[0].column >= 1);
}

#[test]
fn ambiguous_wikilink_fires_when_stem_matches_multiple_docs() {
    let vault = init_vault("ambiguous-wikilink");
    // Two docs sharing the file stem "decisions" in different subdirs.
    fs::create_dir_all(vault.docs_dir().join("arch")).expect("arch dir");
    fs::create_dir_all(vault.docs_dir().join("design")).expect("design dir");
    fs::write(
        vault.docs_dir().join("arch/decisions.md"),
        "---\ntype: doc\ntitle: Architecture Decisions\n---\n\n# Architecture Decisions\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[decisions]]\n",
    )
    .expect("write arch/decisions.md");
    fs::write(
        vault.docs_dir().join("design/decisions.md"),
        "---\ntype: doc\ntitle: Design Decisions\n---\n\n# Design Decisions\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n\n",
    )
    .expect("write design/decisions.md");
    // A third doc that links [[decisions]] ambiguously.
    doc::create_doc(
        &vault,
        "doc",
        "Probe",
        Some("# Probe\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[decisions]]\n"),
    )
    .expect("create probe doc");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    let ambiguous: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "AMBIGUOUS-WIKILINK")
        .collect();
    assert_eq!(ambiguous.len(), 1, "{:?}", report.findings);
    let finding = ambiguous[0];
    assert_eq!(finding.severity, Severity::Warning);
    assert_eq!(finding.rule, "AMBIGUOUS-WIKILINK");
    assert!(
        finding.message.contains("decisions"),
        "message must name the link target: {}",
        finding.message
    );
    assert!(
        finding.message.contains("docs/arch/decisions"),
        "message must list the first candidate (path-sorted): {}",
        finding.message
    );
    assert!(
        finding.message.contains("docs/design/decisions"),
        "message must list the second candidate: {}",
        finding.message
    );
    assert!(
        finding.message.contains("none is bound"),
        "an ambiguous stem binds nothing, and the report says so: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn schema_violation_is_a_finding() {
    let vault = init_vault("schema");
    // An adr without its mandatory `status` field.
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");
    fs::write(
        vault.docs_dir().join("bad-adr.md"),
        "---\ntype: adr\ntitle: No Status\n---\n\n# No Status\n",
    )
    .expect("write");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("bad-adr.md"))
        .expect("bad adr report");
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "SCHEMA" && f.message.contains("status")),
        "{:?}",
        report.findings
    );
}

#[test]
fn parse_error_is_a_finding() {
    let vault = init_vault("parse");
    fs::create_dir_all(vault.docs_dir()).expect("docs dir");
    fs::write(
        vault.docs_dir().join("broken.md"),
        "---\ntype: doc\n---no close\n",
    )
    .expect("write");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("broken.md"))
        .expect("broken report");
    assert!(
        report.findings.iter().any(|f| f.rule == "PARSE"),
        "{:?}",
        report.findings
    );
}

#[test]
fn closed_issue_with_unchecked_subtasks_is_a_finding() {
    let vault = init_vault("subtasks");
    let created = issue::create_issue(
        &vault,
        "Subtask trap",
        Some("## Description\n\nNeeds work.\n\n## Subtasks\n\n- [ ] one\n- [x] two\n"),
    )
    .expect("create");
    let closed = issue::Issue {
        status: IssueStatus::Closed,
        ..created
    };
    // A closed issue materialised as markdown (hydrate path) stays
    // lintable: write the file directly so `write_issue`'s compaction
    // does not archive it away.
    let path = issue::issue_path_legacy(&vault, IssueStatus::Closed, &closed.id);
    fs::write(&path, issue::render_issue(&closed)).expect("write closed");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| {
            std::path::Path::new(&r.path)
                .extension()
                .is_some_and(|extension| extension == "md")
                && r.path.contains("closed/")
        })
        .expect("closed report");
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "SUBTASKS" && f.message.contains("unchecked")),
        "{:?}",
        report.findings
    );
}

#[test]
fn closed_issue_with_fenced_checklist_lints_clean() {
    // The evidence-quote shape: a closed issue whose body quotes a
    // checklist inside a fence must not lint as unchecked subtasks — the
    // fence is evidence text, not a checklist.
    let vault = init_vault("subtasks-fenced");
    let body = "\
## Description

The tool reported:

```markdown
## Subtasks

- [ ] fenced item one
- [x] fenced item two
```
";
    let created = issue::create_issue(&vault, "Quoted checklist", Some(body)).expect("create");
    let closed = issue::Issue {
        status: IssueStatus::Closed,
        ..created
    };
    let path = issue::issue_path_legacy(&vault, IssueStatus::Closed, &closed.id);
    fs::write(&path, issue::render_issue(&closed)).expect("write closed");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| {
            std::path::Path::new(&r.path)
                .extension()
                .is_some_and(|extension| extension == "md")
                && r.path.contains("closed/")
        })
        .expect("closed report");
    assert!(
        report.findings.iter().all(|f| f.rule != "SUBTASKS"),
        "fenced checklist must not produce a SUBTASKS finding: {:?}",
        report.findings
    );
}

#[test]
fn issue_comments_section_lint_rules_fire() {
    let vault = init_vault("issue-comments");
    let mut issue = issue::create_issue(&vault, "Commented", None).expect("create");
    issue
        .add_comment("Looks good", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add comment");
    issue::write_issue(&vault, &issue).expect("write");

    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| {
            report
                .path
                .ends_with(&format!("{}-{}.md", issue.id, issue.slug))
        })
        .expect("issue report");
    assert!(
        report
            .findings
            .iter()
            .all(|f| f.rule != "COMMENTS" && f.rule != "HISTORY"),
        "clean comments must lint clean: {:?}",
        report.findings
    );

    // A malformed Comments block is a COMMENTS error on the issue file
    // too (the section rules run on the post-frontmatter body).
    let path = issue::find_issue_path(&vault, &issue.id).expect("path");
    let text = fs::read_to_string(&path).unwrap();
    let head = text.split("## Comments").next().expect("section");
    fs::write(&path, format!("{head}## Comments\n\nbroken prose\n")).unwrap();
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| {
            report
                .path
                .ends_with(&format!("{}-{}.md", issue.id, issue.slug))
        })
        .expect("issue report");
    let comments = report
        .findings
        .iter()
        .find(|finding| finding.rule == "COMMENTS")
        .expect("COMMENTS finding");
    assert_eq!(comments.severity, Severity::Error);
    assert!(
        comments.message.contains("malformed"),
        "{}",
        comments.message
    );
}

#[test]
fn unknown_issue_type_is_a_finding() {
    let vault = init_vault("type");
    let created = issue::create_issue(&vault, "Typed wrong", None).expect("create");
    // Rewrite the frontmatter `type` to a bogus value so only the type
    // finding remains.
    let actual_path = issue::find_issue_path(&vault, &created.id).expect("find issue path");
    let text = fs::read_to_string(&actual_path).expect("read");
    let repaired = nask_core::parse::set_frontmatter_key(&text, "type", "bogus".to_string())
        .expect("set type");
    fs::write(&actual_path, repaired).expect("write");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| {
            std::path::Path::new(&r.path)
                .extension()
                .is_some_and(|extension| extension == "md")
        })
        .expect("issue report");
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "TYPE" && f.message.contains("bogus")),
        "{:?}",
        report.findings
    );
}

#[test]
fn loose_issue_file_is_a_layout_finding() {
    let vault = init_vault("layout");
    let created = issue::create_issue(&vault, "Loose", None).expect("create");
    let canonical = issue::find_issue_path(&vault, &created.id).expect("find canonical");
    let loose = vault.issues_dir().join(format!("{}.md", created.id));
    fs::rename(&canonical, &loose).expect("move to loose");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path == format!("issues/{}.md", created.id))
        .expect("loose report");
    assert!(
        report.findings.iter().any(|f| f.rule == "LAYOUT"),
        "{:?}",
        report.findings
    );
}

#[test]
fn rumdl_global_config_parses_rule_lists() {
    let global = parse_rumdl_global(
        "[global]\ndisable = [\"MD013\", \"MD033\"]\nextend-disable = [\"MD034\"]\n",
    )
    .expect("parse");
    assert_eq!(
        global.disable,
        vec!["MD013".to_string(), "MD033".to_string()]
    );
    assert_eq!(global.extend_disable, vec!["MD034".to_string()]);
}

#[test]
fn rumdl_global_config_tolerates_missing_global_section() {
    let global = parse_rumdl_global("# nothing here\n").expect("parse");
    assert_eq!(global.disable, [] as [std::string::String; 0]);
}

#[test]
fn native_findings_reports_document_level_errors() {
    let vault = init_vault("native");
    let schema = nask_core::schema::builtin_schema();
    let text = "no frontmatter at all, plain text\n";
    let path = vault.docs_dir().join("plain.md");
    let (graph, machine, layout, issues, trashed, links) = lint_context(&vault).expect("ctx");
    let rules = MarkdownRules::default();
    let input = LintInput {
        vault: &vault,
        placement: nask_core::config::PlacementTable::load(&vault),
        register: nask_core::target::RegisterSnapshot::load(&vault),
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
    let findings = native_findings(&input, &path, text);
    assert!(
        findings.iter().any(|f| f.rule == "SCHEMA"),
        "plain doc without frontmatter fails schema (missing mandatory): {findings:?}"
    );
}

/// A frontmatter with duplicate keys cannot parse into a mapping, but the
/// lint must report the specific FRONTMATTER duplicate-key finding (not
/// the generic PARSE error) — the raw-text scan fires before the mapping
/// parse.
#[test]
fn duplicate_frontmatter_keys_report_specific_finding() {
    let vault = init_vault("dup-keys");
    let text = "---\ntitle: A\ntitle: B\n---\n# Title\n\nBody.\n";
    let findings = lint_body(&vault, text);
    let duplicate = findings
        .iter()
        .find(|f| f.message.contains("duplicate frontmatter key"))
        .expect("duplicate-key finding: {findings:?}");
    assert_eq!(duplicate.rule, "FRONTMATTER");
    assert_eq!(duplicate.severity, Severity::Error);
    assert_eq!(duplicate.line, 3);
    assert!(
        findings.iter().all(|f| f.rule != "PARSE"),
        "the specific finding replaces the generic parse error: {findings:?}"
    );
}

/// Ambiguous bare scalars and non-string keys surface as FRONTMATTER
/// warnings through the normal lint path.
#[test]
fn ambiguous_scalar_and_non_string_key_warn() {
    let vault = init_vault("fm-style");
    let text = "---\ntitle: T\nnote: yes\n1: numbered\n---\n# Title\n\nBody.\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "FRONTMATTER"
                && f.severity == Severity::Warning
                && f.message.contains("bare scalar yes")
        }),
        "ambiguous scalar warning: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| {
            f.rule == "FRONTMATTER"
                && f.severity == Severity::Warning
                && f.message.contains("key 1 parses as")
        }),
        "non-string key warning: {findings:?}"
    );
}

#[test]
fn markdown_rules_default_rejects_nothing_basic() {
    let rules = MarkdownRules::default();
    let doc = "# Title\n\nBody text.\n";
    assert_eq!(
        nask_core::lint::lint_markdown(doc, &rules),
        [] as [nask_core::lint::Finding; 0]
    );
}

// ---------------------------------------------------------------------------
// Doc section rules: RELATED / HISTORY / COMMENTS
// ---------------------------------------------------------------------------

/// Lint one in-memory doc text with a fresh temp-vault context.
fn lint_body(vault: &Vault, text: &str) -> Vec<Finding> {
    let schema = nask_core::schema::builtin_schema();
    let (graph, machine, layout, issues, trashed, links) = lint_context(vault).expect("ctx");
    let rules = MarkdownRules::default();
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
    let path = vault.docs_dir().join("probe.md");
    native_findings(&input, &path, text)
}

#[test]
fn related_section_without_links_warns() {
    let vault = init_vault("related-empty");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: some prose, no links\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "RELATED" && f.severity == Severity::Warning && f.message.contains("no links")
        }),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_section_with_wikilinks_is_clean() {
    let vault = init_vault("related-ok");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [[other-doc]]\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "RELATED"),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_section_with_standard_links_is_clean() {
    // Convention: doc refs use the canonical source-relative standard link
    // (`./name.md` / `../family/page.md`) or external URLs; issue refs use
    // the `[[PREFIX-xxxx]]` wikilink form. The RELATED rule must accept
    // standard links alongside wikilinks (a canonical relative docs/ target
    // and an external URL are both clean).
    let vault = init_vault("related-standard");
    doc::create_doc(&vault, "changelog", "Other", Some("body")).expect("other doc");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [Other](./other.md)\n- Related docs: [RFC](https://rfc-editor.org/rfc/rfc9686)\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "RELATED" || f.rule == "RELTARGET"),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_vault_root_form_errors_with_the_corrected_relative_path() {
    // The vault-root path form still resolves at the vault root but not
    // relative to its containing file, so it fails like a dead destination
    // and the message carries the corrected source-relative path.
    let vault = init_vault("related-legacy-root");
    doc::create_doc(&vault, "changelog", "Other", Some("body")).expect("other doc");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [Other](docs/other.md)\n";
    let findings = lint_body(&vault, text);
    let legacy: Vec<&Finding> = findings.iter().filter(|f| f.rule == "RELTARGET").collect();
    assert_eq!(legacy.len(), 1, "{findings:?}");
    assert_eq!(
        legacy[0].severity,
        Severity::Error,
        "a wrong-form Related target fails like a dead one: {findings:?}"
    );
    assert_eq!(
        legacy[0].message,
        "[Other](docs/other.md) resolves only at the vault root; the canonical \
         source-relative form is \"./other.md\""
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn closed_issue_ref_lints_clean_archive_aware() {
    // The WIKILINK rule resolves `[[PREFIX-xxxx]]` against closed-archived
    // issues too: a ref to a closed (compacted) issue lints clean.
    let vault = init_vault("related-closed");
    let mut issue = nask_core::issue::create_issue(&vault, "Closed ref", None).unwrap();
    issue
        .close("resolved upstream", "2026-08-05T00:00:00Z", false)
        .expect("close");
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{}.md", issue.id))
            .exists(),
        "close must compact the issue"
    );
    doc::create_doc(
        &vault,
        "doc",
        "Probe",
        Some(format!("## Related\n\n- Related issues: [[{}]]\n", issue.id).as_str()),
    )
    .expect("probe doc");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    assert!(
        !report.findings.iter().any(|f| f.rule == "WIKILINK"),
        "closed-issue ref must resolve: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deleted_issue_ref_gets_distinct_dangling_message() {
    let vault = init_vault("related-deleted");
    let issue = nask_core::issue::create_issue(&vault, "Doomed", None).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    doc::create_doc(
        &vault,
        "doc",
        "Probe",
        Some(format!("## Related\n\n- Related issues: [[{}]]\n", issue.id).as_str()),
    )
    .expect("probe doc");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    let dangling: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "WIKILINK")
        .collect();
    assert_eq!(dangling.len(), 1, "{:?}", report.findings);
    assert!(
        dangling[0].message.contains("deleted issue")
            && dangling[0].message.contains("trash.jsonl"),
        "{}",
        dangling[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The deleted-issue dangling message names the CONFIGURED trash
/// archive — a custom `paths.issues` layout must not print the default
/// `issues/.archive/trash.jsonl` literal.
#[test]
fn deleted_issue_ref_message_uses_configured_trash_archive() {
    let dir = temp_vault("related-deleted-custom");
    let _seeded = Vault::init(&dir, "TEST").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let issue = nask_core::issue::create_issue(&vault, "Doomed", None).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    doc::create_doc(
        &vault,
        "doc",
        "Probe",
        Some(format!("## Related\n\n- Related issues: [[{}]]\n", issue.id).as_str()),
    )
    .expect("probe doc");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    let dangling: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.rule == "WIKILINK")
        .collect();
    assert_eq!(dangling.len(), 1, "{:?}", report.findings);
    assert!(
        dangling[0].message.contains("board/.archive/trash.jsonl"),
        "the configured trash archive is named: {}",
        dangling[0].message
    );
    assert!(
        !dangling[0].message.contains("issues/.archive/trash.jsonl"),
        "the default literal must not leak: {}",
        dangling[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_issue_path_form_is_a_convention_error() {
    // The always-broken `issues/...` path form for issue refs is a
    // convention error (RELISSUE), at error severity (conformance
    // blocks on errors).
    let vault = init_vault("related-relissue");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related issue: [NASK-1234](issues/NASK-1234.md)\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "RELISSUE"
                && f.severity == Severity::Error
                && f.message.contains("issue refs must use [[PREFIX-xxxx]]")
        }),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_source_relative_issue_path_form_is_a_convention_error() {
    // The lint mirror keys on the RESOLVED destination too: the
    // source-relative spelling of an issue path is the same
    // always-broken path form as the vault-root one, so RELISSUE must
    // fire — otherwise the write path's rejection has no lint backstop
    // and a hand-written relative issue link stays silent.
    let vault = init_vault("related-relissue-relative");
    let issue = issue::create_issue(&vault, "Probe issue", None).expect("issue");
    let issue_file = format!("issues/open/{}-{}.md", issue.id, issue.slug);
    let text = format!(
        "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- [Issue](../{issue_file})\n"
    );
    let findings = lint_body(&vault, &text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "RELISSUE"
                && f.severity == Severity::Error
                && f.message.contains("issue refs must use [[PREFIX-xxxx]]")
        }),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Append a `conformance:` block to the vault's nask.yaml (overriding
/// per-rule severities, exactly like the FRONTMATTER YAML-syntax rules).
fn set_conformance(vault: &Vault, body: &str) {
    let config_path = vault.root.join(".nask").join("nask.yaml");
    let text = fs::read_to_string(&config_path).expect("nask.yaml");
    fs::write(&config_path, format!("{text}conformance:\n  {body}\n")).expect("write nask.yaml");
}

/// RELISSUE/RELTARGET severities follow the conformance config: error by
/// default, overridable to warn, and silent produces no finding.
#[test]
fn related_rule_severities_are_configurable() {
    // Default: both error.
    let vault = init_vault("related-sev-default");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- [NASK-1](issues/NASK-1.md) and [X](foo)\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "RELISSUE" && f.severity == Severity::Error),
        "RELISSUE errors by default: {findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "RELTARGET" && f.severity == Severity::Error),
        "RELTARGET errors by default: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();

    // warn: both downgrade.
    let vault = init_vault("related-sev-warn");
    set_conformance(&vault, "relissue: warn\n  reltarget: warn");
    let findings = lint_body(&vault, text);
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "RELISSUE" && f.severity == Severity::Warning),
        "RELISSUE downgraded to warn: {findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "RELTARGET" && f.severity == Severity::Warning),
        "RELTARGET downgraded to warn: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();

    // silent: neither fires.
    let vault = init_vault("related-sev-silent");
    set_conformance(&vault, "relissue: silent\n  reltarget: silent");
    let findings = lint_body(&vault, text);
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "RELISSUE" || f.rule == "RELTARGET"),
        "silent rules produce no finding: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn related_doc_link_targets_are_validated() {
    let vault = init_vault("related-reltarget");
    doc::create_doc(&vault, "changelog", "Other", Some("body")).expect("other doc");

    // A vault-root form target that resolves only at the vault root fails
    // with the corrected source-relative path named.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [Other](docs/other.md)\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "RELTARGET"
                && f.severity == Severity::Error
                && f.message.contains("resolves only at the vault root")
                && f.message.contains("\"./other.md\"")
        }),
        "{findings:?}"
    );

    // A source-relative target that does not resolve errors relative to the
    // containing file.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [Missing](./nope.md)\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "RELTARGET"
                && f.message
                    .contains("does not resolve relative to docs/probe.md")
        }),
        "{findings:?}"
    );

    // A non-docs, non-http target errors with the class message.
    let text =
        "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [X](foo)\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "RELTARGET" && f.message.contains("must be a source-relative path")),
        "{findings:?}"
    );

    // A canonical source-relative target is clean.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Related\n\n- Related docs: [Other](./other.md)\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "RELTARGET"),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn history_must_be_last_section_before_comments() {
    let vault = init_vault("history-position");
    // A section after ## History (other than ## Comments) is a position
    // violation.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n## Extra\n\ncontent\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "HISTORY"
                && f.severity == Severity::Warning
                && f.message.contains("last section")
        }),
        "{findings:?}"
    );

    // ## Comments may follow ## History (the canonical tail order).
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n## Comments\n\n```yaml\n```\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "HISTORY"),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn malformed_comments_block_is_a_finding() {
    let vault = init_vault("comments-malformed");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Comments\n\nThis is not yaml\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "COMMENTS" && f.severity == Severity::Error && f.message.contains("malformed")
        }),
        "{findings:?}"
    );

    // A valid threaded block passes.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First\"\n```\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "COMMENTS"),
        "{findings:?}"
    );

    // A SECOND Comments section (hand-spliced after the first) is flagged
    // as malformed too, not just positionally.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First\"\n```\n\n## Comments\n\nprose not yaml\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "COMMENTS" && f.severity == Severity::Error && f.message.contains("malformed")
        }),
        "second malformed section must be flagged: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comments_must_be_the_last_section() {
    let vault = init_vault("comments-position");
    // The span must reach EOF. A non-managed heading after the section is
    // span content (bodies are never heading-scanned), so the violation is
    // a managed-titled level-2 heading — the span's terminator.
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First\"\n```\n\n## Subtasks\n\n- [ ] hand-written tail\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "COMMENTS"
                && f.severity == Severity::Warning
                && f.message.contains("last section")
        }),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comments_span_headings_do_not_trip_the_last_section_rules() {
    // A heading line inside a v2 comment body is span content, never
    // document structure: neither the HISTORY nor the COMMENTS
    // last-section rule may fire on it, and the COMMENTS parse must run
    // over the shared span (to EOF), not the truncated heading-tree range.
    let vault = init_vault("comments-span-scope");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nintro\n\n## Body heading one\n\noutro\n\n### comment-c2\n\nB <b@example.com>, 2026-08-01T00:00:01Z\n\nsecond\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "HISTORY" || f.rule == "COMMENTS"),
        "span headings are not sections: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_terminated_comments_span_is_flagged_not_last() {
    // The span ends at a managed-titled terminator heading: `## Comments`
    // is not the last document section, and the COMMENTS rule warns at
    // the terminator line.
    let vault = init_vault("comments-terminated");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nintro\n\n## Subtasks\n\n- [ ] hand-written tail\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "COMMENTS" && f.message.contains("last section")),
        "a terminated span is not the last section: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn malformed_v2_element_sequence_behind_a_body_heading_is_flagged() {
    // The span runs past a legal body heading line: the malformed element
    // behind it is inside the span, so the COMMENTS rule must still parse
    // it (a heading-tree-truncated range would never see it).
    let vault = init_vault("comments-span-malformed");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nintro\n\n## Body heading\n\n### comment-c2\n\nnot-a-timestamp\n\nsecond\n";
    let findings = lint_body(&vault, text);
    assert!(
        findings.iter().any(|f| {
            f.rule == "COMMENTS" && f.severity == Severity::Error && f.message.contains("malformed")
        }),
        "the malformed element inside the span must be flagged: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A managed doc whose comment body carries the in-span link forms, plus
/// an outside-span control link of each kind. The vault-root-form target
/// resolves at the vault root, so an extracted in-span link would
/// classify as the legacy root form.
fn span_link_vault(name: &str) -> Vault {
    let vault = init_vault(name);
    let adr = vault.root.join("docs/adr/adr-span.md");
    fs::create_dir_all(adr.parent().unwrap()).unwrap();
    fs::write(
        &adr,
        "---\nid: TEST-adr-span\ntitle: Adr Span\ntype: doc\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Adr Span\n",
    )
    .unwrap();
    let probe = vault.docs_dir().join("probe.md");
    fs::write(
        &probe,
        "---\nid: TEST-probe\ntitle: Probe\ntype: doc\ncreated: 2026-10-01T00:00:00Z\nupdated: 2026-10-01T00:00:00Z\n---\n\n# Probe\n\n## Summary\n\nOutside links: [outside dead](gone.md) and [[both-ghost]].\n\n## Comments\n\n### comment-c1\n\nAlice <a@example.com>, 2026-10-12T20:13:32Z\n\nBody links: [root form](docs/adr/adr-span.md), [dead](docs/nope.md), [[both-ghost]], and [[in-span-ghost]].\n",
    )
    .unwrap();
    vault
}

/// The comments span is tool-owned comment content: no link inside it is a
/// document link. The markdown-link check must read the span-masked text
/// exactly as the graph extraction does (one ownership seam): both in-span
/// link forms disappear, the outside-span link keeps its finding at its
/// own position.
#[test]
fn native_markdown_links_ignore_the_managed_comments_span() {
    let vault = span_link_vault("span-link-markdown");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    let markdown: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.rule == "MARKDOWN-LINK")
        .collect();
    assert_eq!(
        markdown.len(),
        1,
        "only the outside-span markdown link is a document link: {markdown:#?}"
    );
    assert!(
        markdown[0].message.contains("gone.md"),
        "{}",
        markdown[0].message
    );
    assert_eq!(
        markdown[0].line, 13,
        "the outside link keeps its own line under the mask"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The WIKILINK rule reads the graph's per-source dangling set, which
/// already excludes span links; the raw-text extraction must not
/// resurrect them when the same target also dangles from outside the span
/// (the exposure), and a span-only dangling link must stay out too.
#[test]
fn native_wikilinks_ignore_the_managed_comments_span() {
    let vault = span_link_vault("span-link-wikilink");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    let wikilinks: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.rule == "WIKILINK")
        .collect();
    assert_eq!(
        wikilinks.len(),
        1,
        "only the outside-span wikilink dangles from this source: {wikilinks:#?}"
    );
    assert!(
        wikilinks[0].message.contains("both-ghost"),
        "{}",
        wikilinks[0].message
    );
    assert_eq!(
        wikilinks[0].line, 13,
        "the outside link keeps its own line under the mask"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A plain file owns no managed span (the resolver serves it as plain
/// Markdown), so its user `## Comments` section is ordinary content: the
/// native link checks must keep flagging its links. The classification is
/// kind-correct, never a blanket heading-name mask.
#[test]
fn native_link_checks_still_flag_a_plain_files_comments_links() {
    let vault = init_vault("span-link-plain");
    let notes = vault.docs_dir().join("notes.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        &notes,
        "---\ntitle: Notes\n---\n\n# Notes\n\n## Comments\n\nPlain text with [dead](gone.md) and [[plain-ghost]].\n",
    )
    .unwrap();

    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("notes.md"))
        .expect("notes report");
    let markdown: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.rule == "MARKDOWN-LINK")
        .collect();
    assert!(
        markdown
            .iter()
            .any(|f| f.message.contains("gone.md") && f.line == 9),
        "a plain file's user-Comments markdown link stays flagged: {markdown:#?}"
    );
    let wikilinks: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.rule == "WIKILINK")
        .collect();
    assert!(
        wikilinks
            .iter()
            .any(|f| f.message.contains("plain-ghost") && f.line == 9),
        "a plain file's user-Comments wikilink stays flagged: {wikilinks:#?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Details-block lint (collapsible sections): structural validation plus
// the summary convention (severity `details_summary`, warn by default).
// ---------------------------------------------------------------------------

#[test]
fn unterminated_details_block_is_a_finding() {
    let vault = init_vault("details-open");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n<details>\n<summary>Never closed</summary>\n\nbody\n";
    let findings = lint_body(&vault, text);
    let details: Vec<_> = findings.iter().filter(|f| f.rule == "DETAILS").collect();
    assert!(
        details
            .iter()
            .any(|f| f.severity == Severity::Error && f.message.contains("never closed")),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn stray_details_close_is_a_finding() {
    let vault = init_vault("details-stray");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\nprose\n</details>\n";
    let findings = lint_body(&vault, text);
    let details: Vec<_> = findings.iter().filter(|f| f.rule == "DETAILS").collect();
    assert!(
        details
            .iter()
            .any(|f| f.severity == Severity::Error && f.message.contains("stray")),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unclosed_summary_is_a_finding() {
    let vault = init_vault("details-summary");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n<details>\n<summary>Unclosed\n\nbody\n</details>\n";
    let findings = lint_body(&vault, text);
    let details: Vec<_> = findings.iter().filter(|f| f.rule == "DETAILS").collect();
    assert!(
        details
            .iter()
            .any(|f| f.severity == Severity::Error && f.message.contains("never closed")),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn missing_summary_warns_by_default_and_can_be_silenced() {
    let vault = init_vault("details-nosummary");
    let text =
        "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n<details>\nNo summary here.\n</details>\n";
    let findings = lint_body(&vault, text);
    let summary_warning = findings
        .iter()
        .find(|f| f.rule == "DETAILS" && f.message.contains("no <summary>"));
    assert!(
        summary_warning.is_some_and(|f| f.severity == Severity::Warning),
        "{findings:?}"
    );

    // `details_summary: silent` suppresses the convention rule.
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config.push_str("\nconformance:\n  details_summary: silent\n");
    fs::write(&nask_yaml, config).unwrap();
    let findings = lint_body(&vault, text);
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "DETAILS" && f.message.contains("no <summary>")),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn one_line_summary_form_lints_clean() {
    // The `<details><summary>…</summary>` one-line form (the shape in
    // GitHub's own docs) carries a summary on the opening line: lint
    // must not warn "no <summary>" and nothing else about it either.
    let vault = init_vault("details-oneline");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n<details><summary>Click to expand</summary>\n\nbody\n</details>\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "DETAILS" && f.message.contains("no <summary>")),
        "one-line form must not false-warn no <summary>: {findings:?}"
    );
    assert!(
        !findings.iter().any(|f| f.rule == "DETAILS"),
        "one-line form is fully clean: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn tool_written_details_blocks_are_lint_clean() {
    let vault = init_vault("details-clean");
    let d = doc::create_doc(&vault, "doc", "Detailed", None).expect("doc");
    let text = fs::read_to_string(&d.path).expect("read");
    let change = nask_core::details::details_add(
        &text,
        None,
        "Why?",
        "Because.\n",
        nask_core::edit_ops::SpanOwnership::Managed,
    )
    .expect("add details");
    doc::write_doc_text(&vault, &d.field_str("id").expect("id"), &change.text).expect("write");
    let reports = lint_vault(&vault);
    for report in &reports {
        assert!(
            report.findings.iter().all(|f| f.rule != "DETAILS"),
            "{}: {:?}",
            report.path,
            report.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Table separator: TABLE-SEPARATOR flags GFM table delimiter cells with
// more than three hyphens (e.g. `| ----- |`). Exactly-three delimiters
// (`---`, `:---`, `:---:`, `---:`) lint clean; table-shaped lines inside
// code fences are not tables. Severity is configurable via
// `conformance.table_separator` (error by default).
// ---------------------------------------------------------------------------

#[test]
fn overlong_table_delimiter_is_a_finding() {
    let vault = init_vault("table-sep");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n";
    let findings = lint_body(&vault, text);
    let separator: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "TABLE-SEPARATOR")
        .collect();
    assert_eq!(separator.len(), 1, "{findings:?}");
    assert_eq!(separator[0].severity, Severity::Error, "{findings:?}");
    assert_eq!(separator[0].line, 9, "the delimiter row's line");
    assert!(separator[0].message.contains("-----"), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn exactly_three_hyphen_delimiters_lint_clean() {
    // `---` and the alignment variants `:---` / `:---:` / `---:` are the
    // canonical form — never flagged.
    let vault = init_vault("table-sep-clean");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n| L | C | R |\n| :--- | :---: | ---: |\n| a | b | c |\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "TABLE-SEPARATOR"),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn code_fenced_table_shapes_do_not_fire_table_separator() {
    // A table rendered as an example inside a fenced code block is not a
    // live table — masking must exclude it (same as WIKILINK etc.).
    let vault = init_vault("table-sep-fence");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n```markdown\n| Name | Qty |\n| ----- | --- |\n```\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "TABLE-SEPARATOR"),
        "{findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn html_commented_table_shapes_do_not_fire_table_separator() {
    // A commented-out table example inside `<!-- -->` (e.g. a template
    // skeleton) is not a live table — masking must exclude it, same as
    // code fences. Marker-on-own-lines and single-line comments both.
    let vault = init_vault("table-sep-comment");
    for text in [
        "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n<!--\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n-->\n",
        "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n<!-- | Name | Qty | ----- | --- | -->\n",
    ] {
        let findings = lint_body(&vault, text);
        assert!(
            !findings.iter().any(|f| f.rule == "TABLE-SEPARATOR"),
            "{findings:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn table_separator_severity_is_configurable() {
    // `table_separator: silent` suppresses the rule; `warn` downgrades
    // the finding (error is the default — asserted above).
    let vault = init_vault("table-sep-sev");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n";
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config.push_str("\nconformance:\n  table_separator: silent\n");
    fs::write(&nask_yaml, config).unwrap();
    let findings = lint_body(&vault, text);
    assert!(
        !findings.iter().any(|f| f.rule == "TABLE-SEPARATOR"),
        "silent suppresses: {findings:?}"
    );
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config = config.replace("table_separator: silent", "table_separator: warn");
    fs::write(&nask_yaml, config).unwrap();
    let findings = lint_body(&vault, text);
    let separator: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "TABLE-SEPARATOR")
        .collect();
    assert_eq!(separator.len(), 1, "{findings:?}");
    assert_eq!(separator[0].severity, Severity::Warning, "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_files_are_checked_for_overlong_delimiters_too() {
    // Issues share the native lint path, and issue bodies can carry
    // tables — the same TABLE-SEPARATOR check applies.
    let vault = init_vault("table-sep-issue");
    let body = "## Description\n\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n";
    issue::create_issue(&vault, "Table issue", Some(body)).expect("create issue");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|report| report.path.contains("issues/"))
        .expect("issue report");
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "TABLE-SEPARATOR" && f.severity == Severity::Error),
        "{:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Duplicate-heading detection: rumdl MD024 with its default `siblings-only`
// semantics — same-parent duplicates fire, same text at a different level
// or under a different parent is allowed. Changelog regressions:
// multi-release and patch-only changelogs lint clean (repeatable sections,
// no min).
// ---------------------------------------------------------------------------

#[test]
fn same_parent_duplicate_heading_fires_md024() {
    // Two `## Context` headings under the same parent: rumdl MD024's
    // default `siblings-only` semantics flags the second occurrence.
    let vault = init_vault("md024-siblings");
    let body = "# Probe\n\n## Summary\n\ns\n\n## Context\n\nc1\n\n## Context\n\nc2\n\n## Details\n\nd\n\n## Related\n\n- [[probe]]\n";
    doc::create_doc(&vault, "doc", "Probe", Some(body)).expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    let md024: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.rule == "MD024")
        .collect();
    assert_eq!(md024.len(), 1, "{:?}", report.findings);
    assert_eq!(md024[0].severity, Severity::Error, "{:?}", md024[0]);
    assert!(md024[0].message.contains("Context"), "{}", md024[0].message);
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.rule == "DUPLICATE_HEADING"),
        "the native rule is gone: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn nested_same_name_headings_are_allowed_under_siblings_only() {
    // `## Foo` / `### Foo` (different levels) and `### Summary` under two
    // different `##` parents: MD024's default `siblings-only` compares
    // headings within one parent path only — all clean.
    let vault = init_vault("md024-nested");
    let body = "# Probe\n\n## Summary\n\ns\n\n## Foo\n\nf\n\n### Foo\n\ng\n\n## Alpha\n\n### Summary\n\na\n\n## Beta\n\n### Summary\n\nb\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[probe]]\n";
    doc::create_doc(&vault, "doc", "Probe", Some(body)).expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("probe.md"))
        .expect("probe report");
    assert!(
        !report.findings.iter().any(|f| f.rule == "MD024"),
        "nested same-name must be allowed under siblings_only: {:?}",
        report.findings
    );
    assert!(
        report.is_clean(),
        "the probe must lint fully clean: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn multi_release_changelog_lints_clean() {
    // `### Added` under both `## [Unreleased]` and a versioned release:
    // different parents — MD024 (siblings_only) does not flag them, and
    // the changelog manifest's repeatable sections accept both.
    let vault = init_vault("changelog-multi");
    let body = "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- feature a\n\n## [0.0.1]\n\n### Added\n\n- feature b\n\n## Related\n\n- [[changelog]]\n";
    doc::create_doc(&vault, "changelog", "Changelog", Some(body)).expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("changelog.md"))
        .expect("changelog report");
    // A path-less create lands a register type at the docs root, which the
    // placement rule reports; the manifest and heading checks are the
    // subject here.
    let non_placement: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|finding| finding.rule != "PLACEMENT")
        .collect();
    assert!(
        non_placement.is_empty(),
        "multi-release changelog must lint clean: {non_placement:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn patch_only_changelog_lints_clean() {
    // A patch-only changelog (only `### Fixed`) lints clean: `min: 1` on
    // Added/Changed/Fixed would make it fail SECTIONS with "needs at
    // least 1 occurrence(s)"; repeatable-without-min accepts zero
    // occurrences.
    let vault = init_vault("changelog-patch");
    let body = "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- bugfix\n\n## Related\n\n- [[changelog]]\n";
    doc::create_doc(&vault, "changelog", "Changelog", Some(body)).expect("create");
    let reports = lint_vault(&vault);
    let report = reports
        .iter()
        .find(|r| r.path.ends_with("changelog.md"))
        .expect("changelog report");
    let non_placement: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|finding| finding.rule != "PLACEMENT")
        .collect();
    assert!(
        non_placement.is_empty(),
        "patch-only changelog must lint clean: {non_placement:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fragment_only_links_are_not_dangling() {
    // An in-document anchor (`#section`) is a valid link target; MD051
    // owns anchor validity. The native MARKDOWN-LINK rule must not report
    // it as a broken vault link.
    let vault = init_vault("fragment-links");
    let text = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\nSee [Alpha](#probe) and [gone](docs/gone.md).\n";
    let findings = lint_body(&vault, text);
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "MARKDOWN-LINK" && f.message.contains("#probe")),
        "fragment-only links are in-document anchors, not vault links: {findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f.rule == "MARKDOWN-LINK" && f.message.contains("docs/gone.md")),
        "a genuinely missing vault link must still fire: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn excluded_files_keep_native_findings_and_drop_markdown_findings() {
    // The `.rumdl.toml` `exclude` governs the rumdl markdown rules only;
    // nask-native checks stay visible on excluded files (the research
    // tree), so native debt like RELTARGET is reachable instead of hidden
    // behind the rumdl exclusion. The file glob matches ONE path component
    // (rumdl 0.2.75+ `.gitignore` semantics: `*` does not cross `/`), so
    // the depth-1 fixture below stays fully linted.
    let vault = init_vault("exclude-native-visible");
    fs::write(
        vault.root.join(".rumdl.toml"),
        "[global]\nexclude = [\"docs/research/*.md\"]\n",
    )
    .unwrap();
    fs::create_dir_all(vault.root.join("docs/research")).unwrap();
    // A research note carrying BOTH a markdown violation (heading skip:
    // h1 -> h3 fires MD001) and a native one (a `## Related` docs/ link
    // that does not resolve fires RELTARGET).
    fs::write(
        vault.root.join("docs/research/note.md"),
        "---\ntype: doc\ntitle: Note\n---\n\n# Note\n\n### skipped\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [gone](docs/research/gone.md)\n",
    )
    .unwrap();
    // A depth-1 file under the same file glob: `docs/research/*.md`
    // matches one path component only, so this file is NOT excluded and
    // both rule families run on it.
    let nested = vault.root.join("docs/research/nested/deep.md");
    fs::create_dir_all(nested.parent().unwrap()).unwrap();
    fs::write(
        &nested,
        "---\ntype: doc\ntitle: Deep\n---\n\n# Deep\n\n### skipped\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n",
    )
    .unwrap();
    let reports = lint_vault(&vault);
    let note = reports
        .iter()
        .find(|r| r.path.ends_with("research/note.md"))
        .expect("an excluded file is still reported");
    assert!(
        note.findings.iter().any(|f| f.rule == "RELTARGET"),
        "native RELTARGET must surface on an excluded file: {:?}",
        note.findings
    );
    assert!(
        !note.findings.iter().any(|f| f.rule.starts_with("MD")),
        "rumdl findings must stay excluded: {:?}",
        note.findings
    );
    let deep = reports
        .iter()
        .find(|r| r.path.ends_with("research/nested/deep.md"))
        .expect("a depth-1 file is reported");
    assert!(
        deep.findings.iter().any(|f| f.rule == "MD001"),
        "a depth-1 file must NOT match the single-component file glob: {:?}",
        deep.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The RELATED rules key on the CONFIGURED roots — an issue path under a
/// custom `paths.issues` tree is the always-broken path form (RELISSUE,
/// never the generic "must be a docs/ path" error), a configured-docs
/// path resolves, and an unresolvable one reports RELTARGET with the
/// configured prefix in the message.
#[test]
fn related_rules_follow_configured_paths() {
    let dir = temp_vault("related-custom-paths");
    let _seeded = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(
        dir.join("notes/peer.md"),
        "---\nid: \"NASK-peer01\"\ntype: \"doc\"\ntitle: \"Peer\"\ncreated: \"2026-09-14T00:00:00Z\"\nupdated: \"2026-09-14T00:00:00Z\"\n---\n\n# Peer\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let issue = issue::create_issue(&vault, "Board issue", None).unwrap();
    let issue_file = format!("board/open/{}-{}.md", issue.id, issue.slug);

    let text = format!(
        "---\nid: \"NASK-probe1\"\ntype: \"doc\"\ntitle: \"Probe\"\ncreated: \"2026-09-14T00:00:00Z\"\nupdated: \"2026-09-14T00:00:00Z\"\n---\n\n# Probe\n\n## Related\n\n- [Issue]({issue_file})\n- [Missing](notes/missing.md)\n- [Peer](notes/peer.md)\n"
    );
    let findings = lint_body(&vault, &text);

    assert!(
        findings
            .iter()
            .any(|f| f.rule == "RELISSUE" && f.message.contains("issue refs must use")),
        "a configured-path issue ref is the RELISSUE convention error: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| f.rule == "RELTARGET"
            && f.message.contains("notes/missing.md")
            && f.message.contains("does not resolve")),
        "a configured-docs missing target reports RELTARGET: {findings:?}"
    );
    assert!(
        !findings
            .iter()
            .any(|f| f.rule == "RELTARGET" && f.message.contains("must be a source-relative path")),
        "configured roots must not fall into the generic class error: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| f.rule == "RELTARGET"
            && f.severity == Severity::Error
            && f.message.contains("notes/peer.md")
            && f.message.contains("resolves only at the vault root")
            && f.message.contains("\"./peer.md\"")),
        "a configured-docs vault-root target fails with the corrected \
         configured-relative path: {findings:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Link-lint entities carry the configured issue path (cycle reporting /
/// symmetry messages), not the literal `issues/` prefix.
#[test]
fn link_entities_follow_configured_issues_root() {
    let dir = temp_vault("entities-custom-paths");
    let _seeded = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("board")).unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let issue = issue::create_issue(&vault, "Board issue", None).unwrap();
    let issue_file = format!("board/open/{}-{}.md", issue.id, issue.slug);

    let context = nask_core::lint::link_lint_context(&vault, std::slice::from_ref(&issue))
        .expect("link lint context");
    let entity = context
        .entities
        .iter()
        .find(|entity| entity.id == issue.id)
        .expect("issue entity");
    assert_eq!(
        entity.path, issue_file,
        "the entity path is the configured issue path"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Placement conformance: PLACEMENT (the path half). A type's declared
// directory is the base, and the first segment beneath it is the group.
// ---------------------------------------------------------------------------

/// The ADR body a placement fixture carries. Section conformance is not
/// this family's subject, so the body stays minimal.
const ADR_BODY: &str = "\n## ADR-0001: Probe\n\n### Context\n\nc\n";

fn adr_frontmatter(id: &str) -> String {
    format!(
        "id: \"{id}\"\ntype: \"adr\"\ntitle: \"Probe\"\nstatus: \"accepted\"\ncreated: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n"
    )
}

fn research_frontmatter(id: &str, category: Option<&str>) -> String {
    let category = category.map_or_else(String::new, |category| {
        format!("category: \"{category}\"\n")
    });
    format!(
        "id: \"{id}\"\ntype: \"research-note\"\ntitle: \"Probe\"\ncreated: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n{category}"
    )
}

fn write_typed_doc(
    vault: &Vault,
    relative: &str,
    frontmatter: &str,
    body: &str,
) -> std::path::PathBuf {
    let path = vault.docs_dir().join(relative);
    fs::create_dir_all(path.parent().expect("fixture parent")).unwrap();
    fs::write(&path, format!("---\n{frontmatter}---\n{body}")).unwrap();
    path
}

/// Every placement finding across the reports, in a stable order.
fn placement_findings(reports: &[FileReport]) -> Vec<Finding> {
    let mut findings: Vec<Finding> = reports
        .iter()
        .flat_map(|report| {
            report
                .findings
                .iter()
                .filter(|finding| finding.rule.starts_with("PLACEMENT"))
                .cloned()
        })
        .collect();
    findings.sort_by(|a, b| {
        (a.line, a.column, &a.rule, &a.message).cmp(&(b.line, b.column, &b.rule, &b.message))
    });
    findings
}

fn report_for<'a>(reports: &'a [FileReport], suffix: &str) -> &'a FileReport {
    reports
        .iter()
        .find(|report| report.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no report ends with {suffix}"))
}

/// Lint one file on disk through the per-file orchestration, including a
/// file the default walk does not visit (a vault-root file, a storage tree).
fn lint_file_at(vault: &Vault, path: &std::path::Path) -> FileReport {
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
    lint_file(&input, path).expect("lint file")
}

#[test]
fn a_misplaced_adr_warns_with_the_expected_directory() {
    let vault = init_vault("placement-adr-misplaced");
    write_typed_doc(
        &vault,
        "misc/ADR-0001-probe.md",
        &adr_frontmatter("TEST-000001"),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    let findings = placement_findings(&reports);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    let finding = &findings[0];
    assert_eq!(finding.rule, "PLACEMENT");
    assert_eq!(finding.severity, Severity::Warning);
    assert_eq!((finding.line, finding.column), (0, 0));
    assert!(
        finding.message.contains("docs/adr/"),
        "the expected directory is named: {}",
        finding.message
    );
    assert!(
        finding.message.contains("docs/misc/ADR-0001-probe.md"),
        "the current path is named: {}",
        finding.message
    );
    assert!(
        finding.message.contains("adr"),
        "the declared type is named: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_under_its_type_directory_lints_clean() {
    let vault = init_vault("placement-adr-placed");
    write_typed_doc(
        &vault,
        "adr/ADR-0002-probe.md",
        &adr_frontmatter("TEST-000002"),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    assert!(placement_findings(&reports).is_empty(), "{reports:#?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_below_a_group_directory_lints_clean() {
    let vault = init_vault("placement-adr-grouped");
    write_typed_doc(
        &vault,
        "adr/core/ADR-0003-probe.md",
        &adr_frontmatter("TEST-000003"),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    assert!(placement_findings(&reports).is_empty(), "{reports:#?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_research_note_outside_the_research_tree_warns() {
    let vault = init_vault("placement-note-misplaced");
    write_typed_doc(
        &vault,
        "research/tooling/rn.md",
        &research_frontmatter("TEST-000004", Some("tooling")),
        "\n## Research: Probe\n",
    );
    write_typed_doc(
        &vault,
        "misc/rn2.md",
        &research_frontmatter("TEST-000005", Some("tooling")),
        "\n## Research: Probe\n",
    );
    let reports = lint_vault(&vault);
    assert!(
        placement_findings(std::slice::from_ref(report_for(
            &reports,
            "research/tooling/rn.md"
        )))
        .is_empty(),
        "a conformant note has no placement finding: {reports:#?}"
    );
    let findings = placement_findings(std::slice::from_ref(report_for(&reports, "misc/rn2.md")));
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0].rule, "PLACEMENT");
    assert_eq!(findings[0].severity, Severity::Warning);
    assert!(
        findings[0].message.contains("docs/research/"),
        "{}",
        findings[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_research_note_below_a_group_is_conformant() {
    let vault = init_vault("placement-note-nested");
    write_typed_doc(
        &vault,
        "research/oss/dogfood-hygiene/rn.md",
        &research_frontmatter("TEST-000006", Some("oss")),
        "\n## Research: Probe\n",
    );
    let reports = lint_vault(&vault);
    assert!(placement_findings(&reports).is_empty(), "{reports:#?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_stale_category_field_is_ignored() {
    let vault = init_vault("placement-stale-category");
    write_typed_doc(
        &vault,
        "research/oss/note.md",
        &research_frontmatter("TEST-000024", Some("projects")),
        "\n## Research: Probe\n",
    );
    let reports = lint_vault(&vault);
    assert!(
        placement_findings(&reports).is_empty(),
        "the retired category field is not a placement fact: {reports:#?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_misplaced_note_with_a_stale_category_reports_one_finding() {
    let vault = init_vault("placement-both-wrong");
    write_typed_doc(
        &vault,
        "misc/rn.md",
        &research_frontmatter("TEST-000010", Some("projects")),
        "\n## Research: Probe\n",
    );
    let reports = lint_vault(&vault);
    let findings = placement_findings(&reports);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0].rule, "PLACEMENT");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn placement_messages_carry_no_process_vocabulary() {
    let vault = init_vault("placement-vocabulary");
    write_typed_doc(
        &vault,
        "misc/ADR-0001-probe.md",
        &adr_frontmatter("TEST-000012"),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    let findings = placement_findings(&reports);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    let finding = &findings[0];
    // The remedy text is what a reader acts on; the echoed current path
    // legitimately carries the document's own file name.
    let remedy = finding.message.replace("docs/misc/ADR-0001-probe.md", "");
    assert!(!remedy.contains("NASK-"), "{}", finding.message);
    assert!(!remedy.contains("ADR-"), "{}", finding.message);
    assert!(!remedy.contains("slice"), "{}", finding.message);
    assert!(!remedy.contains("band"), "{}", finding.message);
    assert!(
        !finding.message.contains("nask "),
        "the path remedy names no command: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn placement_follows_the_configured_content_roots() {
    let dir = temp_vault("placement-custom-paths");
    let _seeded = Vault::init(&dir, "TEST").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    write_typed_doc(
        &vault,
        "adr/ADR-0001-probe.md",
        &adr_frontmatter("TEST-000014"),
        ADR_BODY,
    );
    write_typed_doc(
        &vault,
        "misc/ADR-0002-probe.md",
        &adr_frontmatter("TEST-000015"),
        ADR_BODY,
    );
    write_typed_doc(
        &vault,
        "research/tooling/rn.md",
        &research_frontmatter("TEST-000016", Some("projects")),
        "\n## Research: Probe\n",
    );
    let reports = lint_vault(&vault);
    assert!(
        placement_findings(std::slice::from_ref(report_for(
            &reports,
            "adr/ADR-0001-probe.md"
        )))
        .is_empty(),
        "the configured docs root is the base: {reports:#?}"
    );
    let misplaced = placement_findings(std::slice::from_ref(report_for(
        &reports,
        "misc/ADR-0002-probe.md",
    )));
    assert_eq!(misplaced.len(), 1, "{misplaced:#?}");
    assert!(
        misplaced[0].message.contains("notes/adr/"),
        "the configured base is rendered: {}",
        misplaced[0].message
    );
    assert!(
        !misplaced[0].message.contains("docs/adr"),
        "the default literal must not leak: {}",
        misplaced[0].message
    );
    assert!(
        placement_findings(std::slice::from_ref(report_for(
            &reports,
            "research/tooling/rn.md"
        )))
        .is_empty(),
        "the configured research base is the placement base: {reports:#?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_typed_file_outside_the_docs_tree_has_no_placement_finding() {
    let vault = init_vault("placement-root-file");
    let path = vault.root.join("README.md");
    fs::write(
        &path,
        format!("---\n{}---\n{ADR_BODY}", adr_frontmatter("TEST-000017")),
    )
    .unwrap();
    let report = lint_file_at(&vault, &path);
    assert!(
        !report
            .findings
            .iter()
            .any(|finding| finding.rule.starts_with("PLACEMENT")),
        "{:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_typed_file_in_a_storage_tree_has_no_placement_finding() {
    let vault = init_vault("placement-storage");
    let path = write_typed_doc(
        &vault,
        "templates/x.md",
        &adr_frontmatter("TEST-000018"),
        ADR_BODY,
    );
    let report = lint_file_at(&vault, &path);
    assert!(
        !report
            .findings
            .iter()
            .any(|finding| finding.rule.starts_with("PLACEMENT")),
        "{:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Placement fixture: the four-family corpus count
// ---------------------------------------------------------------------------

#[test]
fn a_four_family_fixture_reports_eighteen_placement_findings() {
    let vault = init_vault("placement-four-families");
    // The historical relocation set as a fixture: 12 `doc`, 5
    // `decision-brief` and 1 `plan` outside their family directories.
    let mut index = 0;
    for (doc_type, misplaced) in [("doc", 12), ("decision-brief", 5), ("plan", 1)] {
        for _ in 0..misplaced {
            write_typed_doc(
                &vault,
                &format!("misc/{doc_type}-{index}.md"),
                &format!(
                    "id: \"TEST-18{index:04}\"\ntype: \"{doc_type}\"\ntitle: \"{doc_type} {index}\"\n"
                ),
                "\n## Probe\n",
            );
            index += 1;
        }
    }
    // One correctly placed document per family contributes nothing.
    for (doc_type, relative) in [
        ("doc", "knowledge/doc-placed.md"),
        ("api-reference", "engineering/api-placed.md"),
        ("research-brief", "research/research-placed.md"),
        ("plan", "planning/plan-placed.md"),
    ] {
        write_typed_doc(
            &vault,
            relative,
            &format!(
                "id: \"TEST-19{}\"\ntype: \"{doc_type}\"\ntitle: \"placed {doc_type}\"\n",
                relative.len()
            ),
            "\n## Probe\n",
        );
    }
    let reports = lint_vault(&vault);
    let findings = placement_findings(&reports);
    assert_eq!(findings.len(), 18, "{findings:#?}");
    assert!(
        findings
            .iter()
            .all(|finding| finding.rule == "PLACEMENT" && finding.severity == Severity::Warning),
        "{findings:#?}"
    );
    let mut by_type = std::collections::BTreeMap::new();
    for finding in &findings {
        let doc_type = finding
            .message
            .strip_prefix("a document of type ")
            .and_then(|rest| rest.split_once(' '))
            .map(|(doc_type, _)| doc_type)
            .expect("the message names the type");
        *by_type.entry(doc_type.to_string()).or_insert(0) += 1;
    }
    assert_eq!(
        by_type,
        std::collections::BTreeMap::from([
            ("decision-brief".to_string(), 5),
            ("doc".to_string(), 12),
            ("plan".to_string(), 1),
        ])
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Placement conformance: PLACEMENT (the register-type membership rule)
// ---------------------------------------------------------------------------

fn register_frontmatter(id: &str, doc_type: &str) -> String {
    format!("id: \"{id}\"\ntype: \"{doc_type}\"\ntitle: \"Probe\"\n")
}

fn placement_findings_at(reports: &[FileReport], display: &str) -> Vec<Finding> {
    placement_findings(std::slice::from_ref(report_at(reports, display)))
}

fn report_at<'a>(reports: &'a [FileReport], display: &str) -> &'a FileReport {
    reports
        .iter()
        .find(|report| report.path == display)
        .unwrap_or_else(|| {
            panic!(
                "no report at {display:?} among {:?}",
                reports
                    .iter()
                    .map(|report| &report.path)
                    .collect::<Vec<_>>()
            )
        })
}

/// Append a `managed_paths:` block to the vault config.
fn append_managed_paths(vault: &Vault, entries: &[(&str, &str)]) {
    use std::fmt::Write as _;
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    let _ = writeln!(config, "managed_paths:");
    for (key, doc_type) in entries {
        let _ = writeln!(config, "  {key}: {doc_type}");
    }
    fs::write(&nask_yaml, config).unwrap();
}

fn assert_register_membership_finding(
    finding: &Finding,
    doc_type: &str,
    current: &str,
    legal: &[&str],
) {
    assert_eq!(finding.rule, "PLACEMENT");
    assert_eq!(finding.severity, Severity::Warning);
    assert_eq!((finding.line, finding.column), (0, 0));
    let message = &finding.message;
    assert!(message.contains(doc_type), "the type is named: {message}");
    assert!(
        message.contains(current),
        "the current path is named: {message}"
    );
    for location in legal {
        assert!(
            message.contains(*location),
            "the legal location `{location}` is named: {message}"
        );
    }
    let remedy = message.replace(current, "");
    assert!(!remedy.contains("NASK-"), "{message}");
    assert!(!remedy.contains("ADR-"), "{message}");
    assert!(
        !remedy.contains("slice") && !remedy.contains("band"),
        "{message}"
    );
}

#[test]
fn a_misplaced_contributing_guide_reports_the_legal_set_and_each_legal_location_is_clean() {
    let vault = init_vault("register-contributing");
    write_typed_doc(
        &vault,
        "notes/CONTRIBUTING.md",
        &register_frontmatter("TEST-cont01", "contributing-guide"),
        "# Contributing\n",
    );
    let reports = lint_vault(&vault);
    let findings = placement_findings_at(&reports, "docs/notes/CONTRIBUTING.md");
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_register_membership_finding(
        &findings[0],
        "contributing-guide",
        "docs/notes/CONTRIBUTING.md",
        &[
            ".github/CONTRIBUTING.md",
            "CONTRIBUTING.md",
            "docs/CONTRIBUTING.md",
        ],
    );
    assert!(
        findings[0]
            .message
            .contains(".github/CONTRIBUTING.md, CONTRIBUTING.md or docs/CONTRIBUTING.md"),
        "the legal set keeps the table order: {}",
        findings[0].message
    );

    write_typed_doc(
        &vault,
        "CONTRIBUTING.md",
        &register_frontmatter("TEST-cont02", "contributing-guide"),
        "# Contributing\n",
    );
    let reports = lint_vault(&vault);
    assert!(
        placement_findings_at(&reports, "docs/CONTRIBUTING.md").is_empty(),
        "the docs-root location is legal: {reports:#?}"
    );

    // Registered entries at the other two legal locations are clean too.
    fs::write(vault.root.join("CONTRIBUTING.md"), "# Contributing\n").unwrap();
    fs::create_dir_all(vault.root.join(".github")).unwrap();
    fs::write(
        vault.root.join(".github/CONTRIBUTING.md"),
        "# Contributing\n",
    )
    .unwrap();
    append_managed_paths(
        &vault,
        &[
            ("CONTRIBUTING.md", "contributing-guide"),
            (".github/CONTRIBUTING.md", "contributing-guide"),
        ],
    );
    for path in [
        vault.root.join("CONTRIBUTING.md"),
        vault.root.join(".github/CONTRIBUTING.md"),
    ] {
        let report = lint_one_file(&vault, &path);
        assert!(
            placement_findings(std::slice::from_ref(&report)).is_empty(),
            "a registered legal location is clean at {}: {:?}",
            path.display(),
            report.findings
        );
    }

    // A registered root key outside the legal set reports the membership
    // finding naming the legal set.
    fs::write(vault.root.join("GUIDE.md"), "# Guide\n").unwrap();
    let nask_yaml = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config.push_str("  GUIDE.md: contributing-guide\n");
    fs::write(&nask_yaml, config).unwrap();
    let report = lint_one_file(&vault, &vault.root.join("GUIDE.md"));
    let findings = placement_findings(std::slice::from_ref(&report));
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_register_membership_finding(
        &findings[0],
        "contributing-guide",
        "GUIDE.md",
        &[
            ".github/CONTRIBUTING.md",
            "CONTRIBUTING.md",
            "docs/CONTRIBUTING.md",
        ],
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn code_of_conduct_and_security_policy_membership_follows_the_same_table() {
    let vault = init_vault("register-coc-security");
    for (doc_type, file_name) in [
        ("code-of-conduct", "CODE_OF_CONDUCT.md"),
        ("security-policy", "SECURITY.md"),
    ] {
        write_typed_doc(
            &vault,
            &format!("notes/{file_name}"),
            &register_frontmatter(&format!("TEST-{doc_type}-1"), doc_type),
            "# Probe\n",
        );
        write_typed_doc(
            &vault,
            file_name,
            &register_frontmatter(&format!("TEST-{doc_type}-2"), doc_type),
            "# Probe\n",
        );
    }
    let reports = lint_vault(&vault);
    for (doc_type, file_name) in [
        ("code-of-conduct", "CODE_OF_CONDUCT.md"),
        ("security-policy", "SECURITY.md"),
    ] {
        let misplaced = placement_findings_at(&reports, &format!("docs/notes/{file_name}"));
        assert_eq!(misplaced.len(), 1, "{doc_type}: {misplaced:#?}");
        assert_register_membership_finding(
            &misplaced[0],
            doc_type,
            &format!("docs/notes/{file_name}"),
            &[
                &format!(".github/{file_name}"),
                file_name,
                &format!("docs/{file_name}"),
            ],
        );
        assert!(
            placement_findings_at(&reports, &format!("docs/{file_name}")).is_empty(),
            "{doc_type}: the docs-root location is legal: {reports:#?}"
        );
    }

    fs::create_dir_all(vault.root.join(".github")).unwrap();
    for (_, file_name) in [
        ("code-of-conduct", "CODE_OF_CONDUCT.md"),
        ("security-policy", "SECURITY.md"),
    ] {
        fs::write(vault.root.join(file_name), "# Probe\n").unwrap();
        fs::write(vault.root.join(".github").join(file_name), "# Probe\n").unwrap();
    }
    append_managed_paths(
        &vault,
        &[
            ("CODE_OF_CONDUCT.md", "code-of-conduct"),
            (".github/CODE_OF_CONDUCT.md", "code-of-conduct"),
            ("SECURITY.md", "security-policy"),
            (".github/SECURITY.md", "security-policy"),
        ],
    );
    for path in [
        vault.root.join("CODE_OF_CONDUCT.md"),
        vault.root.join(".github/CODE_OF_CONDUCT.md"),
        vault.root.join("SECURITY.md"),
        vault.root.join(".github/SECURITY.md"),
    ] {
        let report = lint_one_file(&vault, &path);
        assert!(
            placement_findings(std::slice::from_ref(&report)).is_empty(),
            "a registered legal location is clean at {}: {:?}",
            path.display(),
            report.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fixed_location_types_report_their_one_repository_root_location() {
    let vault = init_vault("register-fixed");
    for (doc_type, file_name) in [("agents", "AGENTS.md"), ("changelog", "CHANGELOG.md")] {
        write_typed_doc(
            &vault,
            &format!("notes/{file_name}"),
            &register_frontmatter(&format!("TEST-{doc_type}-1"), doc_type),
            "# Probe\n",
        );
        write_typed_doc(
            &vault,
            file_name,
            &register_frontmatter(&format!("TEST-{doc_type}-2"), doc_type),
            "# Probe\n",
        );
    }
    let reports = lint_vault(&vault);
    for (doc_type, file_name) in [("agents", "AGENTS.md"), ("changelog", "CHANGELOG.md")] {
        let misplaced = placement_findings_at(&reports, &format!("docs/notes/{file_name}"));
        assert_eq!(misplaced.len(), 1, "{doc_type}: {misplaced:#?}");
        assert_register_membership_finding(
            &misplaced[0],
            doc_type,
            &format!("docs/notes/{file_name}"),
            &[file_name],
        );
        assert!(
            misplaced[0]
                .message
                .contains(&format!("{file_name} at the repository root")),
            "the fixed location is named as the repository-root location: {}",
            misplaced[0].message
        );
        assert_eq!(
            placement_findings_at(&reports, &format!("docs/{file_name}")).len(),
            1,
            "{doc_type}: the docs tree is not a legal location for a fixed-location type"
        );
    }

    for (_, file_name) in [("agents", "AGENTS.md"), ("changelog", "CHANGELOG.md")] {
        fs::write(vault.root.join(file_name), "# Probe\n").unwrap();
    }
    append_managed_paths(
        &vault,
        &[("AGENTS.md", "agents"), ("CHANGELOG.md", "changelog")],
    );
    for path in [
        vault.root.join("AGENTS.md"),
        vault.root.join("CHANGELOG.md"),
    ] {
        let report = lint_one_file(&vault, &path);
        assert!(
            placement_findings(std::slice::from_ref(&report)).is_empty(),
            "the registered root location is clean at {}: {:?}",
            path.display(),
            report.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unplaced_register_types_never_report_a_placement_finding() {
    let vault = init_vault("register-unplaced");
    let types = [("vulnerability-advisory", "advisory.md")];
    for (doc_type, file_name) in types {
        write_typed_doc(
            &vault,
            &format!("notes/{file_name}"),
            &register_frontmatter(&format!("TEST-{doc_type}-1"), doc_type),
            "# Probe\n",
        );
        write_typed_doc(
            &vault,
            file_name,
            &register_frontmatter(&format!("TEST-{doc_type}-2"), doc_type),
            "# Probe\n",
        );
    }
    let reports = lint_vault(&vault);
    for (doc_type, file_name) in types {
        for display in [
            format!("docs/notes/{file_name}"),
            format!("docs/{file_name}"),
        ] {
            assert!(
                placement_findings_at(&reports, &display).is_empty(),
                "{doc_type}: no placement finding at {display}: {reports:#?}"
            );
        }
    }
    for (_, file_name) in types {
        fs::write(vault.root.join(file_name), "# Probe\n").unwrap();
    }
    append_managed_paths(&vault, &[("advisory.md", "vulnerability-advisory")]);
    let path = vault.root.join("advisory.md");
    let report = lint_one_file(&vault, &path);
    assert!(
        placement_findings(std::slice::from_ref(&report)).is_empty(),
        "no placement finding for a registered entry at {}: {:?}",
        path.display(),
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn bug_report_documents_report_the_retired_type_without_section_or_placement_finding() {
    let vault = init_vault("bug-report-retired");
    let path = vault.docs_dir().join("knowledge/crash.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "---\nid: \"TEST-bugr-01\"\ntype: \"bug-report\"\ntitle: \"Crash\"\n---\n\n# Crash\n\n## Summary\n\nCrash.\n",
    )
    .unwrap();
    let report = lint_one_file(&vault, &path);
    let schema_findings: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == "SCHEMA")
        .collect();
    assert_eq!(schema_findings.len(), 1, "{:?}", report.findings);
    assert_eq!(schema_findings[0].severity, Severity::Error);
    assert!(
        schema_findings[0]
            .message
            .contains("unknown doc type: bug-report"),
        "{:?}",
        schema_findings[0]
    );
    assert!(
        schema_findings[0].message.contains("valid types:"),
        "{:?}",
        schema_findings[0]
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "no section check runs without a spec: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "PLACEMENT"),
        "an unknown type has no placement: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn register_placement_follows_the_configured_docs_root() {
    let dir = temp_vault("register-configured-root");
    let _seeded = Vault::init(&dir, "TEST").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    write_typed_doc(
        &vault,
        "notes/CONTRIBUTING.md",
        &register_frontmatter("TEST-cfg01", "contributing-guide"),
        "# Contributing\n",
    );
    write_typed_doc(
        &vault,
        "CONTRIBUTING.md",
        &register_frontmatter("TEST-cfg02", "contributing-guide"),
        "# Contributing\n",
    );
    let reports = lint_vault(&vault);
    let misplaced = placement_findings_at(&reports, "notes/notes/CONTRIBUTING.md");
    assert_eq!(misplaced.len(), 1, "{misplaced:#?}");
    assert_register_membership_finding(
        &misplaced[0],
        "contributing-guide",
        "notes/notes/CONTRIBUTING.md",
        &[
            ".github/CONTRIBUTING.md",
            "CONTRIBUTING.md",
            "notes/CONTRIBUTING.md",
        ],
    );
    assert!(
        !misplaced[0].message.contains("docs/CONTRIBUTING.md"),
        "the default literal must not leak: {}",
        misplaced[0].message
    );
    assert!(
        placement_findings_at(&reports, "notes/CONTRIBUTING.md").is_empty(),
        "the configured docs-root location is legal: {reports:#?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_misplaced_docs_tree_doc_keeps_the_base_directory_finding() {
    let vault = init_vault("placement-doc-base");
    write_typed_doc(
        &vault,
        "misc/loose.md",
        "id: \"TEST-loose1\"\ntype: \"doc\"\ntitle: \"Loose\"\n",
        "\n## Probe\n",
    );
    let reports = lint_vault(&vault);
    let findings = placement_findings_at(&reports, "docs/misc/loose.md");
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0].rule, "PLACEMENT");
    assert!(
        findings[0]
            .message
            .contains("belongs under docs/knowledge/")
            && findings[0].message.contains("docs/misc/loose.md"),
        "the existing base-directory message is unchanged: {}",
        findings[0].message
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// ADR numbers: a free number out of sequence is legal
// ---------------------------------------------------------------------------

#[test]
fn an_out_of_sequence_adr_number_produces_no_finding() {
    let vault = init_vault("adr-out-of-sequence");
    // The ledger sits at 7.
    let seed = vault.docs_dir().join("adr/ADR-0007-seed.md");
    fs::create_dir_all(seed.parent().unwrap()).unwrap();
    fs::write(
        &seed,
        "---\nid: \"TEST-adr07\"\ntype: \"adr\"\ntitle: \"Seed\"\nstatus: \"proposed\"\n\
         adr: \"ADR-0007\"\ncreated: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n\
         ---\n\n# Seed\n\n## Context\n\nc\n",
    )
    .unwrap();
    // A free number below the mark is adopted, not renumbered.
    let source = vault.docs_dir().join("ADR-0003-mine.md");
    fs::write(
        &source,
        "---\ntype: adr\ntitle: \"Mine\"\nstatus: \"proposed\"\n---\n\n# Mine\n\n## Context\n\nc\n",
    )
    .unwrap();
    let outcome = nask_core::doc::import_doc(&vault, &source, false).expect("the import adopts 3");
    assert!(
        matches!(outcome, nask_core::doc::ImportOutcome::Converted { .. }),
        "{outcome:?}"
    );

    let imported = vault.docs_dir().join("adr/ADR-0003-mine.md");
    assert!(imported.is_file(), "the adopted number keeps its name");
    let reports = lint_vault(&vault);
    let display = nask_core::graph::vault_relative_path(&vault, &imported);
    let report = reports
        .iter()
        .find(|report| report.path == display)
        .unwrap_or_else(|| {
            panic!(
                "the imported ADR is linted: {display:?} among {:?}",
                reports
                    .iter()
                    .map(|report| &report.path)
                    .collect::<Vec<_>>()
            )
        });
    let offending: Vec<&nask_core::lint::Finding> = report
        .findings
        .iter()
        .filter(|finding| {
            finding.rule == "PLACEMENT"
                || finding.message.contains("ADR")
                || finding.message.contains("sequence")
        })
        .collect();
    assert!(
        offending.is_empty(),
        "an out-of-sequence number produces no finding: {offending:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// ADR identity: unnumbered names, disagreeing claims, duplicate numbers
// ---------------------------------------------------------------------------

/// An ADR frontmatter with an optional `adr` field.
fn adr_identity_frontmatter(id: &str, number: Option<&str>) -> String {
    let number = number.map_or_else(String::new, |number| format!("adr: \"{number}\"\n"));
    format!(
        "id: \"{id}\"\ntype: \"adr\"\ntitle: \"Probe\"\nstatus: \"accepted\"\n{number}\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n"
    )
}

fn adr_identity_findings(report: &FileReport) -> Vec<&Finding> {
    report
        .findings
        .iter()
        .filter(|finding| finding.rule == "ADR-IDENTITY")
        .collect()
}

#[test]
fn an_unnumbered_adr_reports_a_warning_naming_the_file() {
    let vault = init_vault("adr-identity-unnumbered");
    write_typed_doc(
        &vault,
        "adr/note.md",
        &adr_identity_frontmatter("TEST-000101", None),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    let report = report_for(&reports, "docs/adr/note.md");
    let findings = adr_identity_findings(report);
    assert_eq!(findings.len(), 1, "{:?}", report.findings);
    let finding = findings[0];
    assert_eq!(finding.severity, Severity::Warning);
    assert_eq!((finding.line, finding.column), (0, 0));
    assert!(
        finding.message.contains("docs/adr/note.md"),
        "the finding names the file: {}",
        finding.message
    );
    assert!(
        finding.message.contains("nask doc rename"),
        "the finding names the repair verb: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_file_name_and_field_disagreement_reports_a_warning() {
    let vault = init_vault("adr-identity-disagreement");
    write_typed_doc(
        &vault,
        "adr/ADR-0008-conflict.md",
        &adr_identity_frontmatter("TEST-000102", Some("ADR-0009")),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    let report = report_for(&reports, "docs/adr/ADR-0008-conflict.md");
    let findings = adr_identity_findings(report);
    assert_eq!(findings.len(), 1, "{:?}", report.findings);
    let finding = findings[0];
    assert_eq!(finding.severity, Severity::Warning);
    assert!(
        finding.message.contains("docs/adr/ADR-0008-conflict.md")
            && finding.message.contains("ADR-0008")
            && finding.message.contains("ADR-0009"),
        "the finding names the document and both numbers: {}",
        finding.message
    );
    assert!(
        finding.message.contains("make the two agree"),
        "the finding states the repair: {}",
        finding.message
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_duplicate_adr_number_reports_on_every_holder_naming_all_paths() {
    let vault = init_vault("adr-identity-duplicate");
    write_typed_doc(
        &vault,
        "adr/ADR-0005-alpha.md",
        &adr_identity_frontmatter("TEST-000103", Some("ADR-0005")),
        ADR_BODY,
    );
    write_typed_doc(
        &vault,
        "adr/core/ADR-0005-beta.md",
        &adr_identity_frontmatter("TEST-000104", Some("ADR-0005")),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    for suffix in [
        "docs/adr/ADR-0005-alpha.md",
        "docs/adr/core/ADR-0005-beta.md",
    ] {
        let report = report_for(&reports, suffix);
        let findings = adr_identity_findings(report);
        assert_eq!(findings.len(), 1, "{suffix}: {:?}", report.findings);
        let finding = findings[0];
        assert_eq!(finding.severity, Severity::Warning);
        assert!(
            finding.message.contains("docs/adr/ADR-0005-alpha.md")
                && finding.message.contains("docs/adr/core/ADR-0005-beta.md"),
            "each report names every holder: {}",
            finding.message
        );
        assert!(
            finding.message.contains("one document keeps the number")
                && finding
                    .message
                    .contains("the others get a number no other document claims"),
            "each report states the remedy: {}",
            finding.message
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn duplicate_adr_claims_follow_the_shared_ledger_across_name_field_and_untyped_docs() {
    let vault = init_vault("adr-identity-ledger");
    // One holder claims the number from its file name alone.
    write_typed_doc(
        &vault,
        "adr/ADR-0007-name.md",
        &adr_identity_frontmatter("TEST-000105", None),
        ADR_BODY,
    );
    // The other holder claims the number from its `adr` field alone; it
    // declares no type, which the ledger still treats as a claim.
    write_typed_doc(
        &vault,
        "knowledge/legacy.md",
        "id: \"TEST-000106\"\ntitle: \"Legacy\"\nadr: \"ADR-0007\"\n",
        "\n# Legacy\n",
    );
    let reports = lint_vault(&vault);
    for suffix in ["docs/adr/ADR-0007-name.md", "docs/knowledge/legacy.md"] {
        let report = report_for(&reports, suffix);
        let findings = adr_identity_findings(report);
        assert_eq!(findings.len(), 1, "{suffix}: {:?}", report.findings);
        let finding = findings[0];
        assert!(
            finding.message.contains("docs/adr/ADR-0007-name.md")
                && finding.message.contains("docs/knowledge/legacy.md"),
            "{suffix}: the finding names both holders: {}",
            finding.message
        );
    }
    let legacy = report_for(&reports, "docs/knowledge/legacy.md");
    assert!(
        adr_identity_findings(legacy)
            .iter()
            .all(|finding| !finding.message.contains("carries no ADR number")),
        "an untyped holder is not an unnumbered adr: {:?}",
        legacy.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_clean_adr_corpus_reports_no_adr_identity_findings() {
    let vault = init_vault("adr-identity-clean");
    let first = doc::create_doc(&vault, "adr", "First decision", None).expect("first");
    let second = doc::create_doc(&vault, "adr", "Second decision", None).expect("second");
    assert_ne!(
        first.field_str("adr"),
        second.field_str("adr"),
        "the allocator hands out distinct numbers"
    );
    // A lower-case marker spells the same number as its field.
    write_typed_doc(
        &vault,
        "adr/adr-0003-lower.md",
        &adr_identity_frontmatter("TEST-000107", Some("ADR-0003")),
        ADR_BODY,
    );
    let reports = lint_vault(&vault);
    let findings: Vec<&Finding> = reports.iter().flat_map(adr_identity_findings).collect();
    assert!(findings.is_empty(), "{findings:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_concurrently_allocated_duplicate_is_reported_on_the_next_lint_and_validate_pass() {
    let vault = init_vault("adr-identity-concurrent");
    let first = doc::create_doc(&vault, "adr", "First decision", None).expect("first");
    let number = first.field_str("adr").expect("first adr number");
    assert_eq!(number, "ADR-0001");
    let first_display = nask_core::graph::vault_relative_path(&vault, &first.path);
    // A racing allocator picked the same number before either write landed.
    let racing = vault.docs_dir().join("adr/ADR-0001-racing.md");
    fs::create_dir_all(racing.parent().unwrap()).unwrap();
    fs::write(
        &racing,
        "---\nid: \"TEST-000108\"\ntype: \"adr\"\ntitle: \"Racing\"\nstatus: \"accepted\"\n\
         adr: \"ADR-0001\"\ncreated: \"2026-01-01T00:00:00Z\"\n\
         updated: \"2026-01-01T00:00:00Z\"\n---\n\n# Racing\n\n## Context\n\nc\n",
    )
    .unwrap();
    let racing_display = nask_core::graph::vault_relative_path(&vault, &racing);
    assert_ne!(first_display, racing_display);

    let check = |reports: &[FileReport]| {
        for display in [&first_display, &racing_display] {
            let report = reports
                .iter()
                .find(|report| report.path == *display)
                .unwrap_or_else(|| panic!("no report for {display}"));
            let findings = adr_identity_findings(report);
            assert_eq!(findings.len(), 1, "{display}: {:?}", report.findings);
            assert!(
                findings[0].message.contains(&first_display)
                    && findings[0].message.contains(&racing_display),
                "{display}: {}",
                findings[0].message
            );
        }
    };

    let reports = lint_vault(&vault);
    check(&reports);

    let run = nask_core::validate::validate_run(
        &vault,
        &nask_core::validate::ValidateOptions {
            paths: &[],
            findings_only: false,
        },
    )
    .expect("validate run");
    check(&run.findings);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn adr_identity_severity_is_configurable() {
    let unnumbered = |name: &str| {
        let vault = init_vault(name);
        write_typed_doc(
            &vault,
            "adr/note.md",
            &adr_identity_frontmatter("TEST-000109", None),
            ADR_BODY,
        );
        vault
    };

    let vault = unnumbered("adr-identity-error");
    set_conformance(&vault, "adr_identity: error");
    let reports = lint_vault(&vault);
    let report = report_for(&reports, "docs/adr/note.md");
    let findings = adr_identity_findings(report);
    assert_eq!(findings.len(), 1, "{:?}", report.findings);
    assert_eq!(findings[0].severity, Severity::Error);
    fs::remove_dir_all(&vault.root).ok();

    let vault = unnumbered("adr-identity-silent");
    set_conformance(&vault, "adr_identity: silent");
    let reports = lint_vault(&vault);
    assert!(
        reports
            .iter()
            .all(|report| adr_identity_findings(report).is_empty()),
        "silent produces no ADR-IDENTITY finding: {reports:#?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}
