// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! `validate_run` tests: the shared validate + lint runner
//! both frontends call, so the CLI `validate` and the MCP `validate` tool
//! cannot drift. Covers whole-vault and scoped runs, schema violations vs
//! lint findings, the `findings_only` prune, and the typed target-
//! resolution errors.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::path::PathBuf;

use nask_core::lint::LintError;
use nask_core::validate::{ValidateOptions, validate_run};
use nask_core::vault::Vault;

fn vault_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-validate-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    Vault::init(&vault_dir(name), "TEST").expect("init")
}

/// Append a config block to the vault's `nask.yaml`.
fn append_config(vault: &Vault, block: &str) {
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str(block);
    std::fs::write(&config_path, config).unwrap();
}

/// A scoped validate over one vault-relative path.
fn validate_one(vault: &Vault, path: &str) -> nask_core::validate::ValidateRun {
    let paths = [PathBuf::from(path)];
    validate_run(
        vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect("scoped run")
}

/// A schema-valid, lint-clean doc.
const GOOD_DOC: &str = "---\ntype: \"doc\"\ntitle: \"Good\"\n---\n\n# Good\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- Related docs: [[good]]\n";

/// A schema-valid doc with a dangling link (lint finding, no violation).
const LINTY_DOC: &str = "---\ntype: \"doc\"\ntitle: \"Linty\"\n---\n\n# Linty\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- Related docs: [gone](docs/gone.md)\n";

/// An `adr` without the mandatory `status` field (schema violation).
const BAD_ADR: &str = "---\ntype: \"adr\"\ntitle: \"Bad Adr\"\n---\n\n# Bad Adr\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- Related docs: [[bad-adr]]\n";

fn seed_vault(name: &str) -> Vault {
    let vault = init_vault(name);
    std::fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    std::fs::create_dir_all(vault.docs_dir().join("adr")).unwrap();
    std::fs::write(vault.docs_dir().join("knowledge/good.md"), GOOD_DOC).unwrap();
    std::fs::write(vault.docs_dir().join("knowledge/linty.md"), LINTY_DOC).unwrap();
    std::fs::write(vault.docs_dir().join("adr/bad-adr.md"), BAD_ADR).unwrap();
    vault
}

#[test]
fn a_file_ending_at_a_bare_fence_line_does_not_abort_the_lint_run() {
    // A text whose final bytes are an unpaired bare fence line (no
    // trailing newline): the block scanner must treat it as an open block
    // — the run returns with findings, and the process never aborts on
    // inverted slice bounds. The shape is legal input (any file may end
    // at a bare fence).
    let vault = init_vault("bare-fence-eof");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("bare-fence.md");
    std::fs::write(&path, "# T\n\ntext\n```").unwrap();
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: std::slice::from_ref(&path),
            findings_only: false,
        },
    )
    .expect("the lint run survives a bare fence at EOF");
    assert_eq!(run.validated, 1);
    let report = run
        .findings
        .iter()
        .find(|report| report.path.ends_with("bare-fence.md"))
        .expect("report for the bare-fence file");
    assert!(
        report.blocks.iter().any(|block| !block.pass),
        "the unterminated fence is reported as a block failure: {report:?}"
    );
}

#[test]
fn whole_vault_run_reports_violations_and_findings() {
    // Schema violations and lint findings ride ONE report: the violation
    // list is the schema channel, `findings` the per-file lint channel
    // (both frontends serialize the same shape).
    let vault = seed_vault("whole");
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: false,
        },
    )
    .expect("run");
    assert_eq!(run.validated, 3, "every doc is checked");
    assert_eq!(run.violations.len(), 1, "{:?}", run.violations);
    assert!(
        run.violations[0].contains("bad-adr.md") && run.violations[0].contains("status"),
        "the violation names the file and the missing field: {:?}",
        run.violations
    );
    assert_eq!(run.findings.len(), 3, "clean files are included by default");
    let linty = run
        .findings
        .iter()
        .find(|report| report.path.ends_with("linty.md"))
        .expect("linty report");
    assert!(
        linty
            .findings
            .iter()
            .any(|finding| finding.rule == "MARKDOWN-LINK"),
        "the dangling link is reported: {:?}",
        linty.findings
    );
    let good = run
        .findings
        .iter()
        .find(|report| report.path.ends_with("good.md"))
        .expect("good report");
    assert!(good.is_clean(), "{:?}", good.findings);
}

#[test]
fn paths_scope_both_phases() {
    let vault = seed_vault("scoped");
    let paths = [PathBuf::from("docs/knowledge/linty.md")];
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect("run");
    assert_eq!(run.validated, 1);
    assert_eq!(run.violations, [] as [std::string::String; 0]);
    assert_eq!(run.findings.len(), 1);
    assert!(run.findings[0].path.ends_with("linty.md"));
}

#[test]
fn directory_targets_recurse() {
    let vault = seed_vault("dir");
    let paths = [PathBuf::from("docs")];
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect("run");
    assert_eq!(run.validated, 3);
}

#[test]
fn findings_only_prunes_clean_files() {
    let vault = seed_vault("findings-only");
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .expect("run");
    assert_eq!(run.validated, 3, "the checked count is unchanged");
    assert_eq!(
        run.findings.len(),
        2,
        "only files with findings or failing blocks survive: {:?}",
        run.findings.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    assert!(
        run.findings
            .iter()
            .all(|report| !report.path.ends_with("good.md")),
        "the clean file is pruned"
    );
}

#[test]
fn paths_outside_the_vault_are_rejected() {
    let vault = seed_vault("outside");
    // The sibling file EXISTS: containment binds on canonical forms, so
    // this is a containment rejection, not a not-found fallback.
    let outside = nask_core::test_support::scratch_path(format!(
        "nask-validate-outside-file-{}.md",
        std::process::id()
    ));
    std::fs::write(&outside, "outside\n").unwrap();
    let paths = [outside.clone()];
    let error = validate_run(
        &vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect_err("outside path must be rejected");
    assert!(
        matches!(error, LintError::PathOutsideVault { .. }),
        "{error:?}"
    );
    std::fs::remove_file(&outside).ok();
}

#[test]
fn missing_targets_are_rejected() {
    let vault = seed_vault("missing");
    let paths = [PathBuf::from("docs/nope.md")];
    let error = validate_run(
        &vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect_err("missing path must be rejected");
    assert!(matches!(error, LintError::PathNotFound { .. }), "{error:?}");
}

/// A declared-type document carrying a non-contract id: the id is not an
/// address (path and stem still resolve the document), and `validate` is
/// the aggregate gate — it must name the file, the id and the expected
/// shape rather than report the vault clean.
#[test]
fn validate_reports_a_non_contract_doc_id() {
    let vault = init_vault("id-format");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("legacy-import.md");
    std::fs::write(
        &path,
        "---\nid: alpha-note\ntype: doc\ntitle: Legacy Import\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # Legacy Import\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n\
         ## Related\n\n- Related docs: [[legacy-import]]\n",
    )
    .unwrap();

    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .unwrap();
    assert!(
        run.violations.iter().any(|violation| {
            violation.contains("legacy-import.md")
                && violation.contains("alpha-note")
                && violation.contains("TEST-xxxxxx")
        }),
        "the violation names the file, the id and the expected shape: {:?}",
        run.violations
    );
}

/// Two documents claiming one contract-shaped id: the address resolves to
/// two files, so `validate` names the id and both files.
#[test]
fn validate_reports_duplicate_doc_ids() {
    let vault = init_vault("id-duplicate");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    let text = "---\nid: TEST-dup001\ntype: doc\ntitle: Claimant\n\
                created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
                # Claimant\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n\
                ## Related\n\n- Related docs: [[claimant]]\n";
    std::fs::write(vault.docs_dir().join("first-claimant.md"), text).unwrap();
    std::fs::write(
        vault.docs_dir().join("second-claimant.md"),
        text.replace("title: Claimant", "title: Other Claimant"),
    )
    .unwrap();

    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .unwrap();
    assert!(
        run.violations.iter().any(|violation| {
            violation.contains("TEST-dup001")
                && violation.contains("first-claimant.md")
                && violation.contains("second-claimant.md")
        }),
        "the violation names the id and both files: {:?}",
        run.violations
    );
}

/// A registered file declared `raw` has no required sections and only an
/// optional title, so a scoped validate reports neither a mandatory-field
/// violation nor SCHEMA/SECTIONS findings.
#[test]
fn a_scoped_validate_of_a_registered_raw_file_reports_no_schema_or_section_findings() {
    let vault = init_vault("registered-raw");
    std::fs::write(vault.root.join("AGENTS.md"), "# Guides agents\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    config.push_str("managed_paths:\n  AGENTS.md: raw\n");
    std::fs::write(&config_path, config).unwrap();

    let paths = [PathBuf::from("AGENTS.md")];
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect("scoped run");
    assert_eq!(run.validated, 1);
    assert!(
        run.violations.is_empty(),
        "a registered raw file reports no schema violation: {:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "AGENTS.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SCHEMA" && finding.rule != "SECTIONS"),
        "a registered raw file reports no SCHEMA/SECTIONS findings: {:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// The repository front door validates against the generalised
/// `readme` default — its seven required headings plus the optional
/// `Support` heading; a missing required section and a retitled first
/// heading each report the expected SECTIONS finding.
#[test]
fn a_registered_readme_declared_readme_validates_with_zero_sections_findings() {
    let readme = include_str!("../../../README.md");

    let vault = init_vault("registered-readme-gate");
    std::fs::write(vault.root.join("README.md"), readme).unwrap();
    append_config(
        &vault,
        "conformance:\n  strict: true\nmanaged_paths:\n  README.md: readme\n",
    );
    let run = validate_one(&vault, "README.md");
    assert_eq!(run.validated, 1);
    assert!(run.violations.is_empty(), "{:?}", run.violations);
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the registered README");
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the front door matches every declared heading (seven required plus optional Support): {:?}",
        report.findings
    );
    let shown = nask_core::doc::read_doc(&vault, "./README.md").expect("the README reads");
    assert_eq!(
        nask_core::doc::reported_type(&vault, &shown),
        "readme",
        "the reading surface reports the declared type"
    );
    let listed = nask_core::doc::list_docs(&vault, Some("readme")).expect("typed listing");
    assert!(
        listed
            .docs
            .iter()
            .any(|doc| doc.path.ends_with("README.md")),
        "a typed listing serves the registered README: {:?}",
        listed.docs
    );
    std::fs::remove_dir_all(&vault.root).ok();

    // Negative control: a removed required section is reported by name.
    let without_highlights = readme.replacen("## Highlights\n", "", 1);
    assert_ne!(without_highlights, readme, "the fixture carries Highlights");
    let vault = init_vault("registered-readme-missing-section");
    std::fs::write(vault.root.join("README.md"), without_highlights).unwrap();
    append_config(&vault, "managed_paths:\n  README.md: readme\n");
    let run = validate_one(&vault, "README.md");
    assert!(run.violations.is_empty(), "{:?}", run.violations);
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the registered README");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SECTIONS"
                && finding
                    .message
                    .contains("missing required section: `Highlights`")),
        "{:?}",
        report.findings
    );

    // Negative control: the derived title moves the templated heading.
    let retitled = readme.replacen("# nask\n", "# other\n", 1);
    assert_ne!(retitled, readme, "the fixture opens with the H1 title");
    let vault = init_vault("registered-readme-retitled");
    std::fs::write(vault.root.join("README.md"), retitled).unwrap();
    append_config(&vault, "managed_paths:\n  README.md: readme\n");
    let run = validate_one(&vault, "README.md");
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the registered README");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SECTIONS"
                && finding.message.contains("What {{ title }} is")
                && finding.message.contains("renders to `What other is`")),
        "the finding names the declaration and the rendered heading: {:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// The docs-tree copy of the repository front door (frontmatter plus the
/// same body) conforms strict validation too: seven required headings
/// plus the optional `Support` heading.
#[test]
fn a_docs_tree_readme_copy_conforms_strict_with_optional_support() {
    let readme = include_str!("../../../README.md");
    let vault = init_vault("docs-tree-readme-copy");
    append_config(&vault, "conformance:\n  strict: true\n");
    std::fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    std::fs::write(
        vault.docs_dir().join("knowledge/readme.md"),
        format!("---\ntype: \"readme\"\ntitle: \"nask\"\nid: \"TEST-aaaaaa\"\n---\n\n{readme}"),
    )
    .unwrap();
    let run = validate_one(&vault, "docs/knowledge/readme.md");
    assert!(run.violations.is_empty(), "{:?}", run.violations);
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "docs/knowledge/readme.md")
        .expect("report for the docs-tree copy");
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the docs-tree copy conforms strict validation (seven required plus optional Support): {:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A registered file validates its fields against exactly `{type, title}`:
/// a type with a mandatory field outside it reports the missing field
/// loudly on both the violation and lint channels.
#[test]
fn a_registered_file_reports_a_mandatory_field_outside_type_and_title() {
    let vault = init_vault("registered-custom-mandatory");
    append_config(
        &vault,
        "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n      \
         owner:\n        kind: mandatory\n    sections:\n      - name: \"Summary\"\n        \
         kind: required\nmanaged_paths:\n  ARTICLE.md: article\n",
    );
    std::fs::write(
        vault.root.join("ARTICLE.md"),
        "# Article\n\n## Summary\n\ns.\n",
    )
    .unwrap();
    let run = validate_one(&vault, "ARTICLE.md");
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("ARTICLE.md")
                && violation.contains("missing mandatory field: owner")),
        "{:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "ARTICLE.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA"
                && finding.message == "missing mandatory field: owner"),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the declared section is present: {:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// The derived title chain is the first body heading, then the file stem —
/// never the file's own frontmatter `title`.
#[test]
fn a_registered_file_derives_its_title_from_the_first_heading_then_the_stem() {
    let vault = init_vault("registered-derived-title");
    append_config(
        &vault,
        "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n    \
         sections:\n      - name: \"What {{ title }} is\"\n        kind: required\n\
         managed_paths:\n  ARTICLE.md: article\n  OTHER.md: article\n",
    );
    std::fs::write(
        vault.root.join("ARTICLE.md"),
        "---\ntitle: Stray\n---\n\n# Heading\n\n## What Heading is\n\ns.\n",
    )
    .unwrap();
    let run = validate_one(&vault, "ARTICLE.md");
    assert!(run.violations.is_empty(), "{:?}", run.violations);
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "ARTICLE.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the first body heading, not the stray frontmatter title, resolves the section: {:?}",
        report.findings
    );

    // A heading-less file takes the stem as its title (satisfying the
    // mandatory field) and the templated section renders from it.
    std::fs::write(vault.root.join("OTHER.md"), "Prose with no heading.\n").unwrap();
    let run = validate_one(&vault, "OTHER.md");
    assert!(
        run.violations.is_empty(),
        "the stem supplies the derived title: {:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "OTHER.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SECTIONS"
                && finding.message.contains("renders to `What OTHER is`")),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| !finding.message.contains("missing mandatory field: title")),
        "{:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A built-in witness: an in-place file declared `adr` cannot carry the
/// mandatory `status` field and validation says so loudly.
#[test]
fn a_registered_adr_reports_its_missing_mandatory_status() {
    let vault = init_vault("registered-adr");
    append_config(&vault, "managed_paths:\n  ADR.md: adr\n");
    std::fs::write(
        vault.root.join("ADR.md"),
        "# Decision\n\n### Context\n\nc\n",
    )
    .unwrap();
    let run = validate_one(&vault, "ADR.md");
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("missing mandatory field: status")),
        "{:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "ADR.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA"
                && finding.message == "missing mandatory field: status"),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SECTIONS"
                && finding
                    .message
                    .contains("missing required section: `Decision Drivers`")),
        "section conformance runs for the declared type: {:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A declared type that no longer exists is reported rather than guessed:
/// validation reports the unknown type, never a `raw` fallback, and no
/// section check runs for a spec that does not exist. The file still
/// renders.
#[test]
fn an_unknown_declared_type_reports_the_unknown_type_without_a_section_check() {
    let vault = init_vault("registered-unknown-type");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    append_config(&vault, "managed_paths:\n  README.md: gone-type\n");
    std::fs::write(vault.root.join("README.md"), "# Readme\n\nProse.\n").unwrap();

    let run = validate_one(&vault, "README.md");
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("unknown doc type: gone-type (valid types:")),
        "{:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA"
                && finding.message.contains("unknown doc type: gone-type")),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "no section check runs without a spec: {:?}",
        report.findings
    );

    // The file keeps rendering with its declared type string.
    let shown = nask_core::doc::read_doc(&vault, "./README.md").expect("the file still renders");
    assert!(shown.doc.body.contains("Prose."));

    // The whole-vault run merges the loader's own unknown-type finding.
    let whole = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .expect("whole-vault run");
    let report = whole
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "MANAGED-UNKNOWN-TYPE"
                && finding.message.contains("gone-type")),
        "{:?}",
        report.findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A surviving document that declares the retired `bug-report` type is
/// reported as an unknown doc type with no section check; the file still
/// renders with its declared type string.
#[test]
fn a_bug_report_document_reports_the_retired_type_without_a_section_check() {
    let vault = init_vault("retired-bug-report-doc");
    std::fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    let path = vault.docs_dir().join("knowledge/crash.md");
    std::fs::write(
        &path,
        "---\ntype: bug-report\ntitle: Crash on login\n---\n\n# Crash on login\n\n## Summary\n\nCrash.\n",
    )
    .unwrap();

    let run = validate_one(&vault, "docs/knowledge/crash.md");
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("unknown doc type: bug-report (valid types:")),
        "{:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "docs/knowledge/crash.md")
        .expect("report for the retired-type file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA"
                && finding.severity == nask_core::lint::Severity::Error
                && finding
                    .message
                    .contains("unknown doc type: bug-report (valid types:")),
        "{:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "no section check runs without a spec: {:?}",
        report.findings
    );

    // The file keeps rendering with its declared type string.
    let shown = nask_core::doc::read_doc(&vault, "docs/knowledge/crash.md")
        .expect("the file still renders");
    assert_eq!(shown.field_str("type").as_deref(), Some("bug-report"));
    assert!(shown.doc.body.contains("Crash."));
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A registered entry declaring the retired type is reported by
/// validation as an unknown doc type, never retyped.
#[test]
fn a_registered_bug_report_entry_reports_the_retired_type_without_retyping() {
    let vault = init_vault("registered-bug-report-type");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    append_config(&vault, "managed_paths:\n  README.md: bug-report\n");
    let path = vault.root.join("README.md");
    std::fs::write(&path, "# Readme\n\nProse.\n").unwrap();
    let before = std::fs::read(&path).unwrap();

    let run = validate_one(&vault, "README.md");
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("unknown doc type: bug-report (valid types:")),
        "{:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("report for the registered file");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "SCHEMA"
                && finding
                    .message
                    .contains("unknown doc type: bug-report (valid types:")),
        "{:?}",
        report.findings
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "validation never retypes the file"
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A docs-tree file keeps the frontmatter and required-section contract:
/// a scoped validate still reports the missing mandatory `title` and the
/// missing required sections.
#[test]
fn a_scoped_validate_of_a_docs_tree_file_still_reports_schema_and_sections() {
    let vault = init_vault("docs-tree-control");
    std::fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    let path = vault.docs_dir().join("knowledge/AGENTS.md");
    std::fs::write(&path, "# Guides agents\n").unwrap();

    let paths = [path];
    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .expect("scoped run");
    assert_eq!(run.validated, 1);
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("missing mandatory field: title")),
        "the docs-tree file still reports its schema violation: {:?}",
        run.violations
    );
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "docs/knowledge/AGENTS.md")
        .expect("report for the docs-tree file");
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
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A stale register entry is a vault-level validate finding, reported by
/// path; a scoped run keeps to the targets it was given.
#[test]
fn a_stale_registered_entry_is_reported_by_a_whole_vault_validate() {
    let vault = init_vault("managed-stale");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    std::fs::write(vault.docs_dir().join("good.md"), GOOD_DOC).unwrap();
    let mut config = std::fs::read_to_string(vault.root.join(".nask/nask.yaml")).unwrap();
    config.push_str("managed_paths:\n  README.md: raw\n");
    std::fs::write(vault.root.join(".nask/nask.yaml"), config).unwrap();

    let whole = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .unwrap();
    assert!(
        whole.violations.is_empty(),
        "a stale entry is a finding, not a schema violation: {:?}",
        whole.violations
    );
    let report = whole
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("the stale entry is reported by path");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "MANAGED-STALE" && finding.message.contains("raw")),
        "{report:?}"
    );

    let scoped = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[vault.docs_dir().join("good.md")],
            findings_only: true,
        },
    )
    .unwrap();
    assert!(
        scoped
            .findings
            .iter()
            .all(|report| report.path != "README.md"),
        "a scoped run does not report the register: {:?}",
        scoped.findings
    );
}

/// A whole-vault validate includes a resolvable registered raw file at the
/// same severity as any doc: markdown and native findings fire, SCHEMA and
/// SECTIONS are skipped, and an explicit path is accepted.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers whole-vault inclusion, full-severity findings, scoped exclusion and the stale-entry boundary across one fixture"
)]
fn a_whole_vault_validate_includes_a_registered_raw_file_at_full_severity() {
    let vault = init_vault("registered-whole-vault");
    std::fs::create_dir_all(vault.docs_dir().join("knowledge")).unwrap();
    std::fs::write(vault.docs_dir().join("knowledge/good.md"), GOOD_DOC).unwrap();
    std::fs::write(
        vault.root.join("README.md"),
        "# Readme\n\nTrailing space \n\nSee [[missing-target]].\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n");
    std::fs::write(&config_path, config).unwrap();

    let whole = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: false,
        },
    )
    .expect("whole-vault run");
    assert_eq!(
        whole.validated, 2,
        "the docs-tree doc and the registered file are both checked"
    );
    assert!(whole.violations.is_empty(), "{:?}", whole.violations);
    let report = whole
        .findings
        .iter()
        .find(|report| report.path == "README.md")
        .expect("the registered file has a report");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule == "WIKILINK"
                && finding.severity == nask_core::lint::Severity::Error),
        "the native finding keeps its normal severity: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.rule.starts_with("MD0")),
        "a markdown rule finding fires at normal severity: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SCHEMA" && finding.rule != "SECTIONS"),
        "a registered raw file reports no SCHEMA/SECTIONS findings: {:?}",
        report.findings
    );

    // A scoped run keeps to the docs-tree target it was given.
    let scoped = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[vault.docs_dir().join("knowledge/good.md")],
            findings_only: false,
        },
    )
    .unwrap();
    assert_eq!(scoped.validated, 1);
    assert!(
        scoped
            .findings
            .iter()
            .all(|report| report.path != "README.md"),
        "a scoped run stays scoped: {:?}",
        scoped.findings
    );

    // The explicit-path spellings are accepted and stay scoped.
    for spelling in ["README.md", "./README.md"] {
        let paths = [PathBuf::from(spelling)];
        let run = validate_run(
            &vault,
            &ValidateOptions {
                paths: &paths,
                findings_only: false,
            },
        )
        .unwrap_or_else(|error| panic!("explicit path {spelling:?}: {error}"));
        assert_eq!(run.validated, 1, "{spelling:?}");
        let report = run
            .findings
            .iter()
            .find(|report| report.path.ends_with("README.md"))
            .unwrap_or_else(|| panic!("report for {spelling:?}: {:?}", run.findings));
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.rule == "WIKILINK"),
            "{spelling:?}: {:?}",
            report.findings
        );
        assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.rule != "SCHEMA" && finding.rule != "SECTIONS"),
            "{spelling:?}: {:?}",
            report.findings
        );
    }
    std::fs::remove_dir_all(&vault.root).ok();
}

/// A register finding on a resolvable file joins the file's lint report
/// instead of producing a second report for the same path.
#[test]
fn a_register_finding_on_a_linted_file_merges_into_one_report() {
    let vault = init_vault("registered-merge");
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    std::fs::write(vault.docs_dir().join("good.md"), GOOD_DOC).unwrap();
    std::fs::write(
        vault.root.join("README.md"),
        "---\ntitle: Stale\n---\n\n# Readme\n\nBody.\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n");
    std::fs::write(&config_path, config).unwrap();

    let run = validate_run(
        &vault,
        &ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .unwrap();
    let reports: Vec<_> = run
        .findings
        .iter()
        .filter(|report| report.path == "README.md")
        .collect();
    assert_eq!(
        reports.len(),
        1,
        "one report per path: {:?}",
        run.findings.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    assert!(
        reports[0]
            .findings
            .iter()
            .any(|finding| finding.rule == "MANAGED-FRONTMATTER"),
        "{:?}",
        reports[0].findings
    );
    std::fs::remove_dir_all(&vault.root).ok();
}
