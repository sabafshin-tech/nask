// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Fmt engine tests: the fix-based formatting pipeline over scratch
//! vaults — write and check modes, the protected-range guard, the
//! new-findings gate, hidden-entry and exclude handling, and second-run
//! idempotency.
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

use nask_core::edit_ops::overlong_table_delimiters;
use nask_core::fmt::{FmtError, FmtOptions, format_vault, unified_diff};
use nask_core::lint::{MarkdownRules, lint_markdown};
use nask_core::vault::Vault;

/// Fresh scratch dir under the system temp dir. Vault discovery walks
/// upward, so the scratch must stay off the repository tree — a scratch
/// inside it would resolve the workspace's own vault.
fn temp_dir(name: &str) -> PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-fmt-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    Vault::init(&temp_dir(name), "TEST").expect("init")
}

fn write(vault: &Vault, relative: &str, text: &str) -> PathBuf {
    let path = vault.root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

/// The markdown rule ids firing on `text` under the curated default set.
fn rules_firing(text: &str) -> Vec<String> {
    lint_markdown(text, &MarkdownRules::default())
        .into_iter()
        .map(|finding| finding.rule)
        .collect()
}

/// A plain-markdown file with one MD032 violation: the list is not
/// preceded by a blank line.
const MD032_PLAIN: &str = "# Plain\n\nSome text\n- one\n- two\n\nAfter.\n";

/// The MD032 fix inserts the missing blank line before the list.
const MD032_FIXED: &str = "# Plain\n\nSome text\n\n- one\n- two\n\nAfter.\n";

/// A doc with two MD032 violations: one in the free `## Summary` body and
/// one inside the managed `## History` section.
const DOC_MANAGED_HISTORY: &str = "---\nid: TEST-doc-history\ntitle: History doc\ntype: doc\n---\n\n# History doc\n\n## Summary\n\nSome text\n- one\n\n## History\n- 2026-01-01T00:00:00Z created\n";

#[test]
fn a_fixable_finding_is_fixed_and_written() {
    let vault = init_vault("fix-write");
    let path = write(&vault, "docs/plain.md", MD032_PLAIN);
    assert!(
        rules_firing(MD032_PLAIN).contains(&"MD032".to_string()),
        "fixture must carry the MD032 finding"
    );

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert_eq!(report.checked, 1, "{report:?}");
    assert_eq!(report.changed, 1, "{report:?}");
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(report.unchanged, 0, "{report:?}");
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    let file = &report.files[0];
    assert_eq!(file.path, "docs/plain.md");
    assert!(file.changed && file.wrote, "{file:?}");
    assert!(file.fixed_rules.contains(&"MD032".to_string()), "{file:?}");
    assert!(file.iterations > 0, "{file:?}");
    assert!(file.converged, "{file:?}");
    assert_eq!(
        file.version.as_deref(),
        Some(nask_core::edit_batch::version_for(MD032_FIXED).as_str()),
        "the post-write token names the written bytes"
    );

    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text, MD032_FIXED, "the fixed bytes are on disk");
    assert!(
        !rules_firing(&text).contains(&"MD032".to_string()),
        "the finding is gone: {text:?}"
    );
}

#[test]
fn check_mode_reports_pending_changes_without_writing() {
    let vault = init_vault("check-mode");
    let path = write(&vault, "docs/plain.md", MD032_PLAIN);

    let report = format_vault(
        &vault,
        &[],
        &FmtOptions {
            check: true,
            ..FmtOptions::default()
        },
    )
    .expect("fmt run");

    assert_eq!(report.checked, 1, "{report:?}");
    assert_eq!(report.changed, 1, "{report:?}");
    assert_eq!(report.written, 0, "{report:?}");
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert!(!report.files[0].wrote, "{:?}", report.files[0]);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        MD032_PLAIN,
        "check mode must not write"
    );
}

#[test]
fn a_second_run_is_a_no_op() {
    let vault = init_vault("second-run");
    let path = write(&vault, "docs/plain.md", MD032_PLAIN);

    let first = format_vault(&vault, &[], &FmtOptions::default()).expect("first run");
    assert_eq!(first.written, 1, "{first:?}");
    let fixed = fs::read_to_string(&path).unwrap();

    let second = format_vault(&vault, &[], &FmtOptions::default()).expect("second run");
    assert_eq!(second.checked, 1, "{second:?}");
    assert_eq!(second.changed, 0, "{second:?}");
    assert_eq!(second.unchanged, 1, "{second:?}");
    assert_eq!(second.written, 0, "{second:?}");
    assert!(second.conflicts.is_empty(), "{:?}", second.conflicts);
    assert_eq!(fs::read_to_string(&path).unwrap(), fixed, "bytes stable");
}

#[test]
fn a_managed_range_change_refuses_the_file() {
    let vault = init_vault("managed-range");
    let path = write(&vault, "docs/history.md", DOC_MANAGED_HISTORY);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert_eq!(report.written, 0, "{report:?}");
    assert_eq!(report.conflicts.len(), 1, "{report:?}");
    let conflict = &report.conflicts[0];
    assert_eq!(conflict.path, "docs/history.md");
    assert!(
        conflict.reason.contains("managed range"),
        "the reason names the guard: {conflict:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        DOC_MANAGED_HISTORY,
        "a refused file is never written"
    );
}

#[test]
fn hidden_entries_are_never_formatted() {
    let vault = init_vault("hidden");
    let path = write(&vault, "docs/.trash/old.md", MD032_PLAIN);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert_eq!(
        report.checked, 0,
        "hidden entries are not content: {report:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), MD032_PLAIN);
}

#[test]
fn exclude_globs_are_honoured_and_no_exclude_overrides() {
    let vault = init_vault("exclude");
    write(
        &vault,
        ".rumdl.toml",
        "[global]\nexclude = [\"docs/skip/**\"]\n",
    );
    let path = write(&vault, "docs/skip/skipped.md", MD032_PLAIN);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert_eq!(report.checked, 0, "excluded files are skipped: {report:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), MD032_PLAIN);

    let report = format_vault(
        &vault,
        &[],
        &FmtOptions {
            no_exclude: true,
            ..FmtOptions::default()
        },
    )
    .expect("fmt run");
    assert_eq!(report.checked, 1, "{report:?}");
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), MD032_FIXED);
}

#[test]
fn an_unknown_rule_id_is_an_error() {
    let vault = init_vault("unknown-rule");
    write(&vault, "docs/plain.md", MD032_PLAIN);

    let error = format_vault(
        &vault,
        &[],
        &FmtOptions {
            rules: vec!["MD999".to_string()],
            ..FmtOptions::default()
        },
    )
    .expect_err("an unknown rule id is a usage error");
    let FmtError::Rule(unknown) = &error else {
        panic!("expected the unknown-rule error, got {error:?}");
    };
    assert_eq!(unknown.id, "MD999");
    assert!(error.to_string().contains("MD999"), "{error}");
}

#[test]
fn the_rules_allowlist_restricts_the_fix_pass() {
    let vault = init_vault("rules-allowlist");
    // One MD032 violation (the list) and one MD022 violation (the body
    // line right under `## Section`) — independent regions.
    let text = "# Title\n\nSome text\n- item\n\n## Section\nbody\n";
    let path = write(&vault, "docs/plain.md", text);
    assert!(
        rules_firing(text).contains(&"MD022".to_string()),
        "{text:?}"
    );
    assert!(
        rules_firing(text).contains(&"MD032".to_string()),
        "{text:?}"
    );

    let report = format_vault(
        &vault,
        &[],
        &FmtOptions {
            rules: vec!["MD032".to_string()],
            ..FmtOptions::default()
        },
    )
    .expect("fmt run");
    assert_eq!(report.written, 1, "{report:?}");

    let fixed = fs::read_to_string(&path).unwrap();
    assert!(
        !rules_firing(&fixed).contains(&"MD032".to_string()),
        "the allowlisted rule is fixed: {fixed:?}"
    );
    assert!(
        rules_firing(&fixed).contains(&"MD022".to_string()),
        "a rule outside the allowlist is not fixed: {fixed:?}"
    );
}

#[test]
fn crlf_line_endings_survive_the_fix_pass() {
    let vault = init_vault("crlf");
    let text = "# Plain\r\n\r\nSome text\r\n- one\r\n- two\r\n\r\nAfter.\r\n";
    let path = write(&vault, "docs/plain.md", text);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert_eq!(report.written, 1, "{report:?}");

    let fixed = fs::read_to_string(&path).unwrap();
    assert!(
        fixed.contains("Some text\r\n\r\n- one"),
        "the fix applied: {fixed:?}"
    );
    assert!(
        !fixed.replace("\r\n", "").contains('\n'),
        "the CRLF convention is preserved: {fixed:?}"
    );
}

#[test]
fn explicit_paths_are_vault_contained() {
    let vault = init_vault("containment");
    write(&vault, "docs/plain.md", MD032_PLAIN);

    let outside = nask_core::test_support::scratch_path(format!(
        "nask-fmt-outside-{}.md",
        std::process::id()
    ));
    fs::write(&outside, MD032_PLAIN).unwrap();
    let error = format_vault(
        &vault,
        std::slice::from_ref(&outside),
        &FmtOptions::default(),
    )
    .expect_err("a path outside the vault is rejected");
    assert!(
        matches!(error, FmtError::Lint(_)),
        "path errors ride the lint resolution error: {error:?}"
    );
    assert_eq!(fs::read_to_string(&outside).unwrap(), MD032_PLAIN);

    let missing = vault.root.join("docs").join("missing.md");
    let error = format_vault(&vault, &[missing], &FmtOptions::default())
        .expect_err("a missing path is rejected");
    assert!(error.to_string().contains("missing.md"), "{error}");
}

#[test]
fn the_unified_diff_renders_before_and_after() {
    let diff = unified_diff("docs/plain.md", MD032_PLAIN, MD032_FIXED);
    assert!(diff.contains("--- a/docs/plain.md"), "{diff}");
    assert!(diff.contains("+++ b/docs/plain.md"), "{diff}");
    assert!(diff.contains("@@"), "{diff}");
    assert!(
        diff.lines().any(|line| line == "+"),
        "the inserted blank line renders as an added line: {diff}"
    );
}

/// A file whose pre-existing MD080 message quotes a line ABOVE the MD032
/// fix: the fix inserts a blank line, shifting the quoted line and the
/// finding's own line.
const MD080_SHIFT: &str =
    "# Dup\n\nSome text\n- item\n\n## Section\n\nBody one.\n\n## Section\n\nBody two.\n";

#[test]
fn a_shifted_preexisting_finding_does_not_block_the_fix() {
    let vault = init_vault("shifted-finding");
    let path = write(&vault, "docs/dup.md", MD080_SHIFT);
    let baseline = lint_markdown(MD080_SHIFT, &MarkdownRules::default());
    assert!(
        baseline.iter().any(|finding| finding.rule == "MD080"),
        "the fixture must carry the pre-existing MD080: {baseline:?}"
    );
    assert!(
        baseline.iter().any(|finding| finding.rule == "MD032"),
        "the fixture must carry the MD032 fix: {baseline:?}"
    );

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    let fixed = fs::read_to_string(&path).unwrap();
    let after = lint_markdown(&fixed, &MarkdownRules::default());
    assert!(
        after.iter().any(|finding| finding.rule == "MD080"),
        "the pre-existing MD080 survives the shift: {fixed:?}"
    );
    assert!(
        !after.iter().any(|finding| finding.rule == "MD032"),
        "the MD032 fix landed: {fixed:?}"
    );
}

/// A plain-markdown file whose table delimiter row carries an over-long
/// cell (`-----`) plus a fenced lookalike the fix must leave alone.
const TABLE_OVERLONG: &str = "# Table\n\nSome text.\n\n| a | b |\n| --- | ----- |\n| 1 | 2 |\n\n```text\n| x | y |\n| --- | ----- |\n```\n";

/// The canonical clamp: the delimiter row's over-long cell becomes
/// exactly `---`; header, body, and the fenced lookalike stay
/// byte-identical.
const TABLE_OVERLONG_CLAMPED: &str = "# Table\n\nSome text.\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n```text\n| x | y |\n| --- | ----- |\n```\n";

#[test]
fn a_table_separator_fix_clamps_overlong_delimiters() {
    let vault = init_vault("table-clamp");
    let path = write(&vault, "docs/table.md", TABLE_OVERLONG);
    assert!(
        !overlong_table_delimiters(TABLE_OVERLONG).is_empty(),
        "the fixture must carry the TABLE-SEPARATOR shape"
    );

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.checked, 1, "{report:?}");
    assert_eq!(report.changed, 1, "{report:?}");
    assert_eq!(report.written, 1, "{report:?}");
    let file = &report.files[0];
    assert!(
        file.fixed_rules.contains(&"TABLE-SEPARATOR".to_string()),
        "the native rule is reported: {file:?}"
    );
    let fixed = fs::read_to_string(&path).unwrap();
    assert_eq!(
        fixed, TABLE_OVERLONG_CLAMPED,
        "only the delimiter row changes"
    );
    assert!(
        overlong_table_delimiters(&fixed).is_empty(),
        "the file is TABLE-SEPARATOR-clean: {fixed:?}"
    );
}

/// A valid live issue carrying an over-long delimiter cell in its free
/// `## Description` body.
const ISSUE_TABLE: &str = "---\nid: TEST-table\ntitle: Table issue\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\n| a | b |\n| --- | ----- |\n| 1 | 2 |\n";

/// The clamp lands in the free body; every other byte is untouched.
const ISSUE_TABLE_CLAMPED: &str = "---\nid: TEST-table\ntitle: Table issue\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n";

#[test]
fn an_issue_table_separator_is_clamped() {
    let vault = init_vault("issue-table");
    let path = write(&vault, "issues/open/TEST-table.md", ISSUE_TABLE);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), ISSUE_TABLE_CLAMPED);
}

#[test]
fn an_eof_variant_plain_file_is_repaired_not_refused() {
    let vault = init_vault("eof-variant");
    let variant = format!("{MD032_PLAIN}\n");
    let path = write(&vault, "docs/plain.md", &variant);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    let fixed = fs::read_to_string(&path).unwrap();
    assert_eq!(
        fixed, MD032_FIXED,
        "the MD032 fix lands and the EOF shape is normalised"
    );
}

#[test]
fn an_eof_only_variant_is_normalised() {
    let vault = init_vault("eof-only");
    let path = write(
        &vault,
        "docs/plain.md",
        "# Plain\n\nSome text.\n\nAfter.\n\n\n",
    );

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.changed, 1, "{report:?}");
    assert_eq!(report.written, 1, "{report:?}");
    let file = &report.files[0];
    assert!(
        file.fixed_rules.contains(&"EOF".to_string()),
        "the EOF normalisation is reported: {file:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Plain\n\nSome text.\n\nAfter.\n",
        "trailing blank lines and whitespace are collapsed"
    );
}

#[test]
fn a_crlf_eof_variant_keeps_the_crlf_convention() {
    let vault = init_vault("crlf-eof");
    let variant = "# Plain\r\n\r\nSome text\r\n- one\r\n- two\r\n\r\nAfter.\r\n\r\n";
    let path = write(&vault, "docs/plain.md", variant);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert_eq!(report.written, 1, "{report:?}");

    let fixed = fs::read_to_string(&path).unwrap();
    assert_eq!(
        fixed, "# Plain\r\n\r\nSome text\r\n\r\n- one\r\n- two\r\n\r\nAfter.\r\n",
        "the fix and the EOF collapse both keep the CRLF convention"
    );
    assert!(
        !fixed.replace("\r\n", "").contains('\n'),
        "no bare LF survives: {fixed:?}"
    );
}

/// A doc whose only native repair (the delimiter clamp) would land
/// inside the managed `## History` section.
const DOC_HISTORY_TABLE: &str = "---\nid: TEST-doc-history-table\ntitle: History table doc\ntype: doc\n---\n\n# History table doc\n\n## Summary\n\nFree body.\n\n## History\n\n| a | b |\n| --- | ----- |\n| 1 | 2 |\n";

#[test]
fn a_native_fix_inside_a_managed_range_is_refused() {
    let vault = init_vault("native-managed-range");
    let path = write(&vault, "docs/history-table.md", DOC_HISTORY_TABLE);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert_eq!(report.written, 0, "{report:?}");
    assert_eq!(report.conflicts.len(), 1, "{report:?}");
    assert!(
        report.conflicts[0].reason.contains("managed range"),
        "the reason names the guard: {:?}",
        report.conflicts[0]
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), DOC_HISTORY_TABLE);
}

#[test]
fn a_second_run_is_a_no_op_after_native_fixes() {
    let vault = init_vault("native-second-run");
    let path = write(&vault, "docs/table.md", TABLE_OVERLONG);

    let first = format_vault(&vault, &[], &FmtOptions::default()).expect("first run");
    assert_eq!(first.written, 1, "{first:?}");
    let fixed = fs::read_to_string(&path).unwrap();

    let second = format_vault(&vault, &[], &FmtOptions::default()).expect("second run");
    assert_eq!(second.checked, 1, "{second:?}");
    assert_eq!(second.changed, 0, "{second:?}");
    assert_eq!(second.written, 0, "{second:?}");
    assert!(second.conflicts.is_empty(), "{:?}", second.conflicts);
    assert_eq!(fs::read_to_string(&path).unwrap(), fixed, "bytes stable");
}

#[test]
fn a_rule_restricted_pass_does_not_apply_the_native_fixes() {
    let vault = init_vault("rules-native-scope");
    let path = write(&vault, "docs/table.md", TABLE_OVERLONG);

    let report = format_vault(
        &vault,
        &[],
        &FmtOptions {
            rules: vec!["MD032".to_string()],
            ..FmtOptions::default()
        },
    )
    .expect("fmt run");

    assert_eq!(report.changed, 0, "{report:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), TABLE_OVERLONG);
}

#[test]
fn a_rule_restricted_pass_refuses_a_non_canonical_plain_eof() {
    let vault = init_vault("rules-eof");
    let variant = format!("{MD032_PLAIN}\n");
    let path = write(&vault, "docs/plain.md", &variant);

    let report = format_vault(
        &vault,
        &[],
        &FmtOptions {
            rules: vec!["MD032".to_string()],
            ..FmtOptions::default()
        },
    )
    .expect("fmt run");

    assert_eq!(report.written, 0, "{report:?}");
    assert_eq!(report.conflicts.len(), 1, "{report:?}");
    assert!(
        report.conflicts[0].reason.contains("trailing newline"),
        "{:?}",
        report.conflicts[0]
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), variant);
}

#[test]
fn a_doc_eof_variant_is_out_of_the_eof_scope() {
    // The EOF normalisation is the plain-markdown write shape; docs and
    // issues normalise their EOF through their own writers, so a doc
    // whose only anomaly is the EOF shape stays byte-identical.
    let vault = init_vault("doc-eof-scope");
    let text = "---\nid: TEST-doc-eof\ntitle: Doc eof\ntype: doc\n---\n\n# Doc eof\n\nBody.\n\n";
    let path = write(&vault, "docs/doc-eof.md", text);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");

    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.changed, 0, "{report:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

/// The default walk stays the two content roots, so it never reaches a
/// register entry; an explicit path stays served — formatting an authored
/// file is an explicit act. The default run leaves the file
/// byte-identical, and the explicit run formats it.
#[test]
fn the_default_walk_skips_a_registered_file_and_an_explicit_path_is_served() {
    let vault = init_vault("registered-default-walk");
    let path = write(&vault, "README.md", MD032_PLAIN);
    let before = fs::read_to_string(&path).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("default walk");
    assert_eq!(
        report.checked, 0,
        "the walk enumerates the content roots only: {report:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "`vault fmt` with no arguments leaves the registered file untouched"
    );

    let report = format_vault(
        &vault,
        &[PathBuf::from("README.md")],
        &FmtOptions {
            check: false,
            ..FmtOptions::default()
        },
    )
    .expect("explicit path");
    assert_eq!(report.checked, 1, "the explicit path is served: {report:?}");
    assert!(report.files[0].changed, "the MD032 fix applies: {report:?}");
    assert_ne!(
        fs::read_to_string(&path).unwrap(),
        before,
        "explicit formatting mutates the authored file"
    );
}

/// A doc whose managed comment thread holds a level-2 body heading and a
/// generated reply heading (`####`): the heading sequence skips level 3
/// unless the comments span is masked from the fix pass.
const COMMENT_HEADING_DOC: &str = "---\nid: TEST-comment-heading\ntitle: Probe\ntype: raw\n---\n\n# Probe\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n## Probe heading\n\nFirst body line.\n\nA second paragraph.\n\n#### comment-c1-r1\n\nBob <bob@example.com>, 2026-08-06T18:18:00Z\n\nReply body.\n";

#[test]
fn a_comment_body_heading_with_a_reply_does_not_conflict() {
    let folded = nask_core::fold::fold_managed_tail(COMMENT_HEADING_DOC);
    assert!(folded.contains("<details>"), "{folded}");
    for (label, text) in [("bare", COMMENT_HEADING_DOC), ("folded", folded.as_str())] {
        let vault = init_vault(&format!("comment-heading-{label}"));
        let path = write(&vault, "docs/probe.md", text);

        let check = format_vault(
            &vault,
            &[],
            &FmtOptions {
                check: true,
                ..FmtOptions::default()
            },
        )
        .expect("fmt check");
        assert_eq!(check.checked, 1, "{label}: {check:?}");
        assert!(check.conflicts.is_empty(), "{label}: {:?}", check.conflicts);
        assert_eq!(check.changed, 0, "{label}: {check:?}");
        assert_eq!(check.unchanged, 1, "{label}: {check:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "{label}");

        let run = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt write run");
        assert!(run.conflicts.is_empty(), "{label}: {:?}", run.conflicts);
        assert_eq!(run.changed, 0, "{label}: {run:?}");
        assert_eq!(run.written, 0, "{label}: {run:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "{label} write");
    }
}

#[test]
fn the_fix_pass_masks_the_comments_span_and_restores_it() {
    let vault = init_vault("mask-comments-span");
    let text = "---\nid: TEST-fmt-mask\ntitle: Mask\ntype: raw\n---\n\n# Mask\n\nSome text\n- one\n- two\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n## Probe heading   \n\nFirst body line.\n- hazard item\n\n#### comment-c1-r1\n\nBob <bob@example.com>, 2026-08-06T18:18:00Z\n\nReply body.\n";
    let path = write(&vault, "docs/mask.md", text);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    let file = &report.files[0];
    assert!(
        file.fixed_rules.contains(&"MD032".to_string()),
        "the outside fix is reported: {file:?}"
    );
    let fixed = fs::read_to_string(&path).unwrap();
    assert!(
        fixed.contains("Some text\n\n- one\n- two"),
        "outside fix applied: {fixed:?}"
    );
    let comments_start = text.find("## Comments").expect("comments span");
    let fixed_start = fixed.find("## Comments").expect("comments span survives");
    assert_eq!(
        &fixed[fixed_start..],
        &text[comments_start..],
        "the comments span is restored byte-for-byte"
    );
    assert!(
        fixed.contains("## Probe heading   "),
        "trailing spaces inside the body stay verbatim: {fixed:?}"
    );

    let second = format_vault(&vault, &[], &FmtOptions::default()).expect("second run");
    assert!(second.conflicts.is_empty(), "{:?}", second.conflicts);
    assert_eq!(second.changed, 0, "{second:?}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        fixed,
        "the second run is a no-op"
    );
}

#[test]
fn fixes_before_the_comments_span_restore_it_at_its_shifted_offset() {
    let vault = init_vault("shifted-comments-span");
    let before = "---\nid: TEST-fmt-shift\ntitle: Shift\ntype: raw\n---\n\n# Shift\n\nSome text\n- item\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n## Body heading\n\nBody.\n\n#### comment-c1-r1\n\nBob <bob@example.com>, 2026-08-06T18:18:00Z\n\nReply.\n";
    let prefix = "---\nid: TEST-fmt-shift\ntitle: Shift\ntype: raw\n---\n\n# Shift\n\nSome text\n\n- item\n\n";
    let span = &before[before.find("## Comments").expect("comments span")..];
    let expected = format!("{prefix}{span}");
    let path = write(&vault, "docs/shift.md", before);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        expected,
        "the span lands at its shifted offset byte-identically"
    );
}

#[test]
fn a_restored_span_only_fix_is_not_reported_as_applied() {
    let vault = init_vault("restored-span-fixed-rules");
    let text = "---\nid: TEST-fmt-span-rules\ntitle: Span rules\ntype: raw\n---\n\n# Span rules\n\nSome text\n- one\n- two\n\n## Comments   \n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n";
    let path = write(&vault, "docs/probe.md", text);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(
        report.files[0].fixed_rules,
        vec!["MD032".to_string()],
        "a fix discarded by the span restore is not reported"
    );
    let fixed = fs::read_to_string(&path).unwrap();
    assert!(fixed.contains("## Comments   \n"), "{fixed:?}");
    assert!(fixed.contains("Some text\n\n- one\n- two"), "{fixed:?}");
}

#[test]
fn a_plain_markdown_user_comments_section_is_still_fixed() {
    let vault = init_vault("plain-comments-unowned");
    let before = "# Notes\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nSome text\n- one\n- two\n";
    let path = write(&vault, "docs/plain.md", before);

    let report = format_vault(&vault, &[], &FmtOptions::default()).expect("fmt run");
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(report.written, 1, "{report:?}");
    let fixed = fs::read_to_string(&path).unwrap();
    assert!(
        fixed.contains("Some text\n\n- one\n- two"),
        "a user Comments region is ordinary markdown: {fixed:?}"
    );
}
