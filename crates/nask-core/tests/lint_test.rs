// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Lint tests: embedded block validation, markdown rules via rumdl,
//! nask-native checks, and per-file lint reports.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::lint::{
    Finding, MarkdownRules, NativeFixScope, Severity, fix_markdown_scoped, lint_markdown,
    lint_markdown_scoped, parse_rumdl_config, parse_rumdl_global, validate_blocks,
    validate_blocks_in_mode,
};
use nask_core::lint_block::{BlockError, BlockFinding, BlockParserMode, parse_blocks_mode};

/// `validate_blocks` returns one report per fenced block whose language is
/// renderable-as-markdown (mermaid, katex, math, plantuml, gantt).
fn reports_for(doc: &str) -> Vec<BlockFinding> {
    validate_blocks(doc)
}

// ---------------------------------------------------------------------------
// lint.blocks config gate: strict | heuristic, default heuristic,
// unknown value → loud error.
// ---------------------------------------------------------------------------

#[test]
fn blocks_mode_defaults_to_heuristic_when_unconfigured() {
    assert_eq!(
        parse_blocks_mode("").unwrap(),
        BlockParserMode::Heuristic,
        "empty config defaults to heuristic"
    );
    assert_eq!(
        parse_blocks_mode("prefix: NASK\n").unwrap(),
        BlockParserMode::Heuristic,
        "a config without lint.blocks defaults to heuristic"
    );
}

#[test]
fn blocks_mode_accepts_strict_and_heuristic_values() {
    assert_eq!(
        parse_blocks_mode("lint:\n  blocks: strict\n").unwrap(),
        BlockParserMode::Strict
    );
    assert_eq!(
        parse_blocks_mode("lint:\n  blocks: heuristic\n").unwrap(),
        BlockParserMode::Heuristic
    );
}

#[test]
fn blocks_mode_rejects_unknown_values_loudly() {
    // Typed error channel: `BlockError::UnknownMode`, never an anonymous
    // `String` — and the prose is stable.
    let error = parse_blocks_mode("lint:\n  blocks: pedantic\n").expect_err("must reject");
    let BlockError::UnknownMode { value } = &error else {
        panic!("expected UnknownMode, got {error:?}");
    };
    assert_eq!(value, "pedantic");
    let rendered = error.to_string();
    assert!(
        rendered.contains("pedantic"),
        "error names the bad value: {rendered}"
    );
    assert!(
        rendered.contains("strict") && rendered.contains("heuristic"),
        "error lists the valid values: {rendered}"
    );
}

#[test]
fn blocks_mode_rejects_non_string_values_loudly() {
    let cases = [
        ("lint:\n  blocks: {bogus: nope}\n", "{...}"),
        ("lint:\n  blocks: [strict]\n", "[strict]"),
        ("lint:\n  blocks: 5\n", "5"),
        ("lint:\n  blocks: true\n", "true"),
        ("lint:\n  blocks:\n", "null"),
    ];
    for (config, expected) in cases {
        let error = parse_blocks_mode(config).expect_err("non-string value must reject");
        let BlockError::UnknownMode { value } = &error else {
            panic!("expected UnknownMode for {config:?}, got {error:?}");
        };
        assert_eq!(value, expected, "rendered value for {config:?}");
        assert_eq!(
            error.to_string(),
            format!("unknown lint.blocks value \"{expected}\" (valid: strict, heuristic)"),
            "error rendering for {config:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Strict-mode block validation: official parsers behind the lint.blocks
// gate — merman-analysis for mermaid/gantt, katex-rs for katex/math;
// plantuml stays structural. The parity matrix below runs the same corpus
// through both modes and pins the deltas.
// ---------------------------------------------------------------------------

/// Strict-mode reports for a document.
fn strict_reports_for(doc: &str) -> Vec<BlockFinding> {
    validate_blocks_in_mode(doc, BlockParserMode::Strict)
}

#[test]
fn strict_valid_flowchart_passes_like_heuristic() {
    let doc = "```mermaid\ngraph TD\nA-->B\n```\n";
    assert!(reports_for(doc)[0].pass, "heuristic passes");
    let report = &strict_reports_for(doc)[0];
    assert!(report.pass, "strict passes: {:?}", report.message);
    assert!(
        report.diagnostics.is_empty(),
        "no diagnostics on a clean block: {:?}",
        report.diagnostics
    );
}

#[test]
fn strict_dangling_mermaid_edge_fails_where_heuristic_passes() {
    let doc = "```mermaid\ngraph TD\nA --> B -->\n```\n";
    let heuristic = &reports_for(doc)[0];
    assert!(heuristic.pass, "heuristic misses the dangling edge");
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass, "strict catches the dangling edge");
    let diagnostic = &strict.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.rule, "merman.parse.diagram_parse");
    // Content line 2 (`A --> B -->`) + the opening fence at document
    // line 1 → document line 3, column 12 (end of the edge line).
    assert_eq!(diagnostic.line, 3, "span offsets past the opening fence");
    assert_eq!(diagnostic.column, 12);
    assert!(
        diagnostic
            .message
            .contains("expected node identifier, edge label"),
        "parser's own message: {}",
        diagnostic.message
    );
    let message = strict.message.as_deref().expect("failure message");
    assert!(message.contains("will not render"), "{message}");
}

#[test]
fn strict_bad_gantt_line_fails_with_the_refined_error_span() {
    let doc = "```gantt\ngantt\n    title My Plan\n    dateFormat YYYY-MM-DD\n    section S\n    badline without task syntax\n```\n";
    let heuristic = &reports_for(doc)[0];
    assert!(heuristic.pass, "heuristic passes the bad gantt line");
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass, "strict catches the bad gantt line");
    // merman-analysis merges the parse/recovery pair into one error
    // diagnostic (`merge_duplicate_parse_recovery_diagnostic` in the
    // analyzer's `recovery.rs`): the parse span is refined to the
    // offending statement, and no separate
    // `merman.parse.recovered_editor_facts` warning is emitted.
    assert_eq!(
        strict.diagnostics.len(),
        1,
        "the recovery diagnostic is merged into the parse error: {:?}",
        strict.diagnostics
    );
    let error = &strict.diagnostics[0];
    assert_eq!(error.severity, Severity::Error);
    assert_eq!(error.rule, "merman.parse.diagram_parse");
    assert_eq!(
        error.line, 6,
        "unrecognized-statement error on the bad line, offset to the document"
    );
    assert_eq!(error.column, 5);
    assert!(
        error.message.contains("unrecognized statement"),
        "parser's own message: {}",
        error.message
    );
}

#[test]
fn strict_frac_unclosed_fails_where_heuristic_passes() {
    let doc = "```katex\n\\frac{a}{b\n```\n";
    let heuristic = &reports_for(doc)[0];
    assert!(
        heuristic.pass,
        "heuristic passes \\frac{{a}}{{b (brace diff 1 ≤ 4)"
    );
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass, "strict catches the unclosed macro argument");
    let diagnostic = &strict.diagnostics[0];
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.rule, "katex.parse");
    assert_eq!(
        diagnostic.line, 2,
        "error on the first content line, offset to the document"
    );
    assert_eq!(
        diagnostic.column, 11,
        "EOF position maps one past the 10-byte content"
    );
    assert!(
        diagnostic.message.contains("KaTeX parse error"),
        "katex-rs's own message: {}",
        diagnostic.message
    );
}

#[test]
fn comment_only_mermaid_is_valid_in_both_modes_locked_oq2() {
    let doc = "```mermaid\n%% a comment only\n```\n";
    let heuristic = &reports_for(doc)[0];
    assert!(
        heuristic.pass,
        "heuristic accepts comment-only (locked OQ2): {:?}",
        heuristic.message
    );
    let strict = &strict_reports_for(doc)[0];
    assert!(
        strict.pass,
        "strict accepts comment-only mermaid (locked OQ2): {:?}",
        strict.message
    );
    assert_eq!(
        strict.diagnostics,
        [] as [nask_core::lint::BlockDiagnostic; 0]
    );
}

#[test]
fn comment_only_mermaid_multi_line_is_valid_in_both_modes() {
    let doc = "```mermaid\n%% a\n%% b\n```\n";
    let heuristic = &reports_for(doc)[0];
    assert!(
        heuristic.pass,
        "heuristic accepts multi-line comment-only: {:?}",
        heuristic.message
    );
    let strict = &strict_reports_for(doc)[0];
    assert!(
        strict.pass,
        "strict accepts multi-line comment-only: {:?}",
        strict.message
    );
    assert_eq!(
        strict.diagnostics,
        [] as [nask_core::lint::BlockDiagnostic; 0]
    );
}

#[test]
fn comment_only_gantt_is_valid_in_both_modes() {
    let doc = "```gantt\n%% plan only\n```\n";
    assert!(
        reports_for(doc)[0].pass,
        "heuristic accepts comment-only gantt: {:?}",
        reports_for(doc)[0].message
    );
    assert!(
        strict_reports_for(doc)[0].pass,
        "strict accepts comment-only gantt: {:?}",
        strict_reports_for(doc)[0].message
    );
}

#[test]
fn comment_only_with_blank_lines_is_valid_in_both_modes() {
    let doc = "```mermaid\n%% header\n\n%% body\n```\n";
    let heuristic = &reports_for(doc)[0];
    assert!(
        heuristic.pass,
        "blank lines between comments stay valid: {:?}",
        heuristic.message
    );
    assert!(strict_reports_for(doc)[0].pass);
}

#[test]
fn strict_stray_dollar_fails_with_katex_message() {
    let doc = "```katex\nx = \\sum_{i=1}^{n} i $\n```\n";
    assert!(!reports_for(doc)[0].pass, "heuristic fails odd dollars");
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass, "strict fails the stray dollar");
    assert!(
        strict.diagnostics[0].message.contains("KaTeX parse error"),
        "KaTeX's own message: {}",
        strict.diagnostics[0].message
    );
    assert_eq!(strict.diagnostics[0].column, 22);
}

#[test]
fn strict_span_is_offset_past_leading_document_content() {
    let doc = "# Title\n\nIntro text.\n\n```mermaid\ngraph TD\nA --> B -->\n```\n";
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass);
    assert_eq!(strict.start_line, 5, "fence on document line 5");
    let diagnostic = &strict.diagnostics[0];
    // Content line 2 (`A --> B -->`) sits on document line 5 + 2 = 7.
    assert_eq!(diagnostic.line, 7, "content span offset by the fence line");
}

#[test]
fn strict_plantuml_stays_structural() {
    let doc = "```plantuml\n@startuml\nAlice -> Bob: hi\n```\n";
    let strict = &strict_reports_for(doc)[0];
    assert!(
        !strict.pass,
        "plantuml keeps structural validation in strict mode"
    );
    let diagnostic = &strict.diagnostics[0];
    assert_eq!(diagnostic.rule, "plantuml.structural");
    assert_eq!(diagnostic.severity, Severity::Error);
    assert!(
        diagnostic.message.contains("@enduml"),
        "the structural message: {}",
        diagnostic.message
    );
}

#[test]
fn strict_unterminated_fence_fails_like_heuristic() {
    let doc = "# Title\n\n```mermaid\ngraph TD\nA-->B\n";
    let heuristic = &reports_for(doc)[0];
    assert!(!heuristic.pass);
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass);
    assert!(
        strict.diagnostics.is_empty(),
        "fence failures are not parser diagnostics"
    );
}

#[test]
fn strict_empty_katex_fails_like_heuristic() {
    let doc = "```katex\n```\n";
    assert!(!reports_for(doc)[0].pass, "heuristic rejects empty math");
    let strict = &strict_reports_for(doc)[0];
    assert!(!strict.pass, "strict rejects empty math (nask-level check)");
    assert_eq!(strict.diagnostics[0].rule, "katex.empty");
    assert_eq!(strict.diagnostics[0].severity, Severity::Error);
}

#[test]
fn strict_brace_mismatch_fails_like_heuristic() {
    let doc = "```katex\nx = { { { { { { 1\n```\n";
    assert!(!reports_for(doc)[0].pass, "heuristic fails gross imbalance");
    assert!(
        !strict_reports_for(doc)[0].pass,
        "strict fails via KaTeX: {:?}",
        strict_reports_for(doc)[0].diagnostics
    );
}

#[test]
fn strict_unknown_diagram_type_fails_like_heuristic() {
    let doc = "```mermaid\nflorwchart TD\nA-->B\n```\n";
    assert!(!reports_for(doc)[0].pass, "heuristic rejects the typo type");
    let strict = &strict_reports_for(doc)[0];
    assert!(
        !strict.pass,
        "strict rejects via merman: {:?}",
        strict.message
    );
    assert_eq!(strict.diagnostics[0].rule, "merman.parse.no_diagram");
}

#[test]
fn strict_empty_mermaid_fails_like_heuristic() {
    let doc = "```mermaid\n```\n";
    assert!(
        !reports_for(doc)[0].pass,
        "heuristic rejects empty diagrams"
    );
    assert!(
        !strict_reports_for(doc)[0].pass,
        "strict rejects empty diagrams (no_diagram)"
    );
}

#[test]
fn strict_valid_gantt_passes_like_heuristic() {
    let doc = "```gantt\ngantt\n    title My Plan\n    dateFormat YYYY-MM-DD\n    section S\n    task: a, 2024-01-01, 30d\n```\n";
    assert!(reports_for(doc)[0].pass, "heuristic passes");
    assert!(strict_reports_for(doc)[0].pass, "strict passes");
}

#[test]
fn strict_non_renderable_languages_stay_unvalidated() {
    let doc = "```rust\nfn main() {}\n```\n";
    assert_eq!(
        strict_reports_for(doc),
        [] as [nask_core::lint::BlockFinding; 0]
    );
}

#[test]
fn plantuml_block_missing_enduml_fails_with_rendering_message() {
    let doc = "# PlantUML\n\n```plantuml\n@startuml\nAlice -> Bob: hi\n```\n";
    let reports = reports_for(doc);
    assert_eq!(reports.len(), 1, "one plantuml block expected");
    let report = &reports[0];
    assert!(!report.pass, "block without @enduml must fail");
    let message = report.message.as_deref().expect("failure message");
    assert!(
        message.contains("will not render"),
        "message must explain rendering impact: {message}"
    );
    assert!(
        message.contains("@enduml"),
        "message names the missing token: {message}"
    );
    assert_eq!(report.lang, "plantuml");
    assert_eq!(report.start_line, 3);
    // end_line is the closing fence line (matches `doc codeblock list`).
    assert_eq!(report.end_line, 6);
}

#[test]
fn plantuml_block_with_start_and_end_passes() {
    let doc = "```plantuml\n@startuml\nAlice -> Bob: hi\n@enduml\n```\n";
    let reports = reports_for(doc);
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert!(
        report.pass,
        "complete plantuml block must pass: {:?}",
        report.message
    );
    assert!(report.message.is_none());
}

#[test]
fn plantuml_block_missing_startuml_fails() {
    let doc = "```plantuml\nAlice -> Bob: hi\n@enduml\n```\n";
    let report = &reports_for(doc)[0];
    assert!(!report.pass);
    assert!(
        report
            .message
            .as_deref()
            .is_some_and(|m| m.contains("@startuml")),
        "{:?}",
        report.message
    );
}

#[test]
fn katex_block_with_unbalanced_dollars_fails() {
    let doc = "```katex\nx = \\sum_{i=1}^{n} i $\n```\n";
    let report = &reports_for(doc)[0];
    assert!(!report.pass, "odd dollar count must fail");
    let message = report.message.as_deref().expect("failure message");
    assert!(message.contains("will not render"), "{message}");
    assert!(
        message.contains('$'),
        "message names the unbalanced marker: {message}"
    );
}

#[test]
fn katex_block_with_balanced_dollars_passes() {
    let doc = "```katex\nx = \\sum_{i=1}^{n} i\n```\n";
    let report = &reports_for(doc)[0];
    assert!(
        report.pass,
        "block display math must pass: {:?}",
        report.message
    );
}

#[test]
fn katex_block_with_dangling_begin_fails() {
    let doc = "```math\n\\begin{cases}\nx &= 1\n```\n";
    let report = &reports_for(doc)[0];
    assert!(!report.pass);
    assert!(
        report
            .message
            .as_deref()
            .is_some_and(|m| m.contains("\\begin")),
        "{:?}",
        report.message
    );
}

#[test]
fn katex_block_with_gross_brace_mismatch_fails() {
    let doc = "```katex\nx = { { { { { { 1\n```\n";
    let report = &reports_for(doc)[0];
    assert!(!report.pass, "gross brace imbalance must fail");
}

#[test]
fn mermaid_block_with_unknown_diagram_type_fails() {
    let doc = "```mermaid\nflorwchart TD\nA-->B\n```\n";
    let report = &reports_for(doc)[0];
    assert!(!report.pass);
    let message = report.message.as_deref().expect("failure message");
    assert!(message.contains("will not render"), "{message}");
    assert!(
        message.contains("florwchart"),
        "names the bad token: {message}"
    );
}

#[test]
fn mermaid_block_valid_flowchart_passes() {
    let doc = "```mermaid\ngraph TD\nA-->B\n```\n";
    let report = &reports_for(doc)[0];
    assert!(report.pass, "{:?}", report.message);
}

#[test]
fn mermaid_block_empty_fails() {
    let doc = "```mermaid\n```\n";
    let report = &reports_for(doc)[0];
    assert!(!report.pass, "empty diagram must fail");
}

#[test]
fn gantt_block_without_gantt_keyword_fails() {
    let doc = "```gantt\ntitle My Plan\ndateFormat YYYY-MM-DD\n```\n";
    let report = &reports_for(doc)[0];
    assert!(
        !report.pass,
        "gantt block must start with the gantt keyword"
    );
}

#[test]
fn gantt_block_valid_passes() {
    let doc = "```gantt\ngantt\n    title My Plan\n    dateFormat YYYY-MM-DD\n    section S\n    task: a, 2024-01-01, 30d\n```\n";
    let report = &reports_for(doc)[0];
    assert!(report.pass, "{:?}", report.message);
}

#[test]
fn unterminated_fence_is_reported_as_block_failure() {
    let doc = "# Title\n\n```mermaid\ngraph TD\nA-->B\n";
    let reports = reports_for(doc);
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert!(!report.pass);
    assert!(
        report
            .message
            .as_deref()
            .is_some_and(|m| m.contains("fence")),
        "{:?}",
        report.message
    );
}

#[test]
fn non_renderable_languages_are_not_validated() {
    let doc = "```rust\nfn main() {}\n```\n\n```python\nprint(1)\n```\n";
    assert!(
        reports_for(doc).is_empty(),
        "rust/python blocks are not validated"
    );
}

#[test]
fn block_indices_are_document_order_1_based() {
    let doc = "```mermaid\ngraph TD\nA\n```\n\n```plantuml\n@startuml\nA\n@enduml\n```\n";
    let reports = reports_for(doc);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].index, 1);
    assert_eq!(reports[0].lang, "mermaid");
    assert_eq!(reports[1].index, 2);
    assert_eq!(reports[1].lang, "plantuml");
}

#[test]
fn comments_do_not_count_as_diagram_content() {
    let doc = "```mermaid\n%% a comment only\ngraph TD\nA-->B\n```\n";
    let report = &reports_for(doc)[0];
    assert!(
        report.pass,
        "leading %% comments are fine: {:?}",
        report.message
    );
}

#[test]
fn markdown_rules_report_heading_skip_with_position() {
    let doc = "# H1\n\n### Skipped H2\n";
    let rules = MarkdownRules::default();
    let findings = lint_markdown(doc, &rules);
    let md001 = findings
        .iter()
        .find(|f| f.rule == "MD001")
        .unwrap_or_else(|| panic!("MD001 missing: {findings:?}"));
    assert_eq!(md001.line, 3, "heading skip is on line 3");
    assert!(md001.column >= 1);
    assert_eq!(md001.severity, Severity::Error);
    assert_ne!(md001.message, "");
}

#[test]
fn markdown_rules_respect_disabled_rule_lists() {
    let doc = "# H1\n\n### Skipped H2\n";
    let rules = MarkdownRules::with_disabled(&["MD001"]);
    let findings = lint_markdown(doc, &rules);
    assert!(
        findings.iter().all(|f| f.rule != "MD001"),
        "MD001 must be disabled: {findings:?}"
    );
}

#[test]
fn markdown_rules_leave_wikilinks_alone() {
    let doc = "# Title\n\nSee [[Other Doc]] and [[Target|alias]].\n";
    let rules = MarkdownRules::default();
    let findings = lint_markdown(doc, &rules);
    assert!(
        findings.iter().all(|f| !f.message.contains("[[")),
        "no rule should fire on plain wikilinks: {findings:?}"
    );
}

// ---------------------------------------------------------------------------
// MD060 table format: curated default-on with compact style, vault
// `.rumdl.toml` `[MD060]` overrides, and the parse_rumdl_config
// extension (per-rule sections).
// ---------------------------------------------------------------------------

/// A padded (aligned) table: nask's pre-compact writer shape. MD060
/// compact flags every non-single-space cell.
const PADDED_TABLE: &str = "| Name  | Age |\n| --- | --- |\n| Alice | 30  |\n";

/// The canonical compact table: single spaces, `---` delimiters.
const COMPACT_TABLE: &str = "| Name | Age |\n| --- | --- |\n| Alice | 30 |\n";

/// The MD060 findings `lint_markdown` reports for `text` under `rules`.
fn md060_findings(text: &str, rules: &MarkdownRules) -> Vec<Finding> {
    lint_markdown(text, rules)
        .into_iter()
        .filter(|finding| finding.rule == "MD060")
        .collect()
}

#[test]
fn default_rules_enable_md060_with_compact_style() {
    // MD060 is opt-in in rumdl's registry (absent from the default set,
    // style "any"); nask's curated default set enables it
    // with compact style — padded (aligned) tables fire, single-space
    // compact tables pass idempotently.
    let rules = MarkdownRules::default();
    let findings = md060_findings(PADDED_TABLE, &rules);
    assert!(
        !findings.is_empty(),
        "a padded table must fire MD060 under the curated default: {findings:?}"
    );
    assert!(
        md060_findings(COMPACT_TABLE, &rules).is_empty(),
        "a compact table must pass MD060 under the curated default"
    );
}

#[test]
fn md060_section_style_override_relaxes_the_check() {
    // `[MD060] style = "any"` replaces the curated compact default: the
    // rule detects and preserves whatever style a table uses, so a
    // consistently aligned (padded) table does not fire — while a
    // compact table stays clean. (A *mixed* shape — padded cells with a
    // compact delimiter — has no preserved style and still fires.)
    let aligned_table = "| Name  | Age |\n| ----- | --- |\n| Alice | 30  |\n";
    let parsed = parse_rumdl_config("[MD060]\nstyle = \"any\"\n").expect("parse");
    assert_eq!(
        parsed.md060.as_ref().map(|section| section.style.as_str()),
        Some("any")
    );
    let rules = MarkdownRules::from_rumdl_config(&parsed);
    assert!(
        md060_findings(aligned_table, &rules).is_empty(),
        "style=any must preserve a consistently aligned table"
    );
    assert!(
        md060_findings(COMPACT_TABLE, &rules).is_empty(),
        "style=any must keep a compact table clean"
    );
}

#[test]
fn md060_section_enabled_false_turns_the_rule_off() {
    let parsed = parse_rumdl_config("[MD060]\nenabled = false\n").expect("parse");
    let rules = MarkdownRules::from_rumdl_config(&parsed);
    assert!(
        md060_findings(PADDED_TABLE, &rules).is_empty(),
        "[MD060] enabled=false must drop the rule from the curated default"
    );
}

#[test]
fn global_rule_lists_turn_md060_off() {
    // The existing `[global]` lists stay authoritative over the curated
    // default: disable and extend-disable both remove MD060.
    for toml in [
        "[global]\ndisable = [\"MD060\"]\n",
        "[global]\nextend-disable = [\"MD060\"]\n",
    ] {
        let parsed = parse_rumdl_config(toml).expect("parse");
        let rules = MarkdownRules::from_rumdl_config(&parsed);
        assert!(
            md060_findings(PADDED_TABLE, &rules).is_empty(),
            "MD060 must be off under {toml:?}"
        );
    }
}

#[test]
fn explicit_enable_list_without_md060_excludes_it() {
    // An explicit `[global] enable` set replaces the curated default
    // wholesale (rumdl filter semantics): MD060 is not re-added.
    let parsed = parse_rumdl_config("[global]\nenable = [\"MD001\"]\n").expect("parse");
    let rules = MarkdownRules::from_rumdl_config(&parsed);
    assert!(
        md060_findings(PADDED_TABLE, &rules).is_empty(),
        "MD060 must not be re-added behind an explicit enable set"
    );
}

#[test]
fn md060_section_enabled_false_wins_over_explicit_global_enable() {
    // `[MD060] enabled = false` is authoritative even against an
    // explicit `[global] enable` /
    // `extend-enable` that includes MD060 — MD060's `check()` never
    // consults `config.enabled` (load-time only in rumdl 0.2.55), so a
    // disabled rule must be dropped from the filtered set, not left
    // firing.
    for toml in [
        "[global]\nenable = [\"MD060\", \"MD001\"]\n\n[MD060]\nenabled = false\n",
        "[global]\nextend-enable = [\"MD060\"]\n\n[MD060]\nenabled = false\n",
    ] {
        let parsed = parse_rumdl_config(toml).expect("parse");
        let rules = MarkdownRules::from_rumdl_config(&parsed);
        assert!(
            md060_findings(PADDED_TABLE, &rules).is_empty(),
            "[MD060] enabled=false must beat the explicit enable under {toml:?}"
        );
    }
}

#[test]
fn parse_rumdl_config_honors_md060_and_ignores_unknown_sections() {
    let parsed = parse_rumdl_config(
        "[global]\ndisable = [\"MD013\"]\n\n[MD060]\nstyle = \"compact\"\naligned-delimiter = true\n\n[MD013]\nline-length = 100\n",
    )
    .expect("parse");
    assert_eq!(parsed.global.disable, vec!["MD013".to_string()]);
    let section = parsed.md060.expect("md060 section parsed");
    assert_eq!(section.style, "compact");
    assert!(section.aligned_delimiter);
    assert!(section.enabled, "section default is enabled");
}

#[test]
fn parse_rumdl_config_defaults_and_malformed_fall_back() {
    // No sections at all: defaults, no MD060 section.
    let parsed = parse_rumdl_config("# nothing here\n").expect("parse");
    assert_eq!(parsed.global.disable, [] as [std::string::String; 0]);
    assert!(parsed.md060.is_none());
    // Unknown per-rule sections are ignored (v1 scope: only [MD060]).
    let parsed = parse_rumdl_config("[MD013]\nline-length = 100\n").expect("parse");
    assert!(parsed.md060.is_none());
    // Malformed TOML is a loud Err; the vault loader falls back to the
    // curated defaults and the CLI reports the config problem separately.
    assert!(parse_rumdl_config("not toml [").is_err());
}

#[test]
fn parse_rumdl_global_keeps_its_global_only_contract() {
    // Regression guard: the `[global]`-only view (used by the CLI's
    // config reporting) still parses rule lists and ignores per-rule
    // sections.
    let global = parse_rumdl_global("[global]\ndisable = [\"MD013\"]\n[MD060]\nstyle = \"any\"\n")
        .expect("parse");
    assert_eq!(global.disable, vec!["MD013".to_string()]);
}

// ---------------------------------------------------------------------------
// Rule-set expansion: MD031/032/034/040/058 are default-on (left
// NASK_DEFAULT_DISABLE), and the opt-in rules MD070, MD073, MD080, MD083,
// MD084, MD085, MD088 are curated default-on. MD001/MD014/MD064 are
// default-on too; the tests below pin the whole set: each rule fires on its
// violation fixture, the canonical doc/issue shapes stay clean, and the
// canonical edge cases stay disabled (MD012, MD013, MD025, MD033, MD072,
// MD082).
// ---------------------------------------------------------------------------

/// The findings `lint_markdown` reports for `text` under `rules`, filtered
/// to one rule id.
fn findings_for(text: &str, rules: &MarkdownRules, rule: &str) -> Vec<Finding> {
    lint_markdown(text, rules)
        .into_iter()
        .filter(|finding| finding.rule == rule)
        .collect()
}

/// Assert that `rule` fires at least once on `text` under the default set.
fn assert_default_fires(text: &str, rule: &str) {
    let rules = MarkdownRules::default();
    let findings = findings_for(text, &rules, rule);
    assert!(
        !findings.is_empty(),
        "MD{rule} must fire on its fixture under the curated default: {text:?}"
    );
}

// ---------------------------------------------------------------------------
// Inline rumdl-disable parity with the fix engine
// ---------------------------------------------------------------------------

#[test]
fn inline_rumdl_disable_directives_suppress_lint_findings() {
    // The in-process fix coordinator filters warnings
    // through `filter_warnings_by_inline_config` before fixing, so
    // `nask lint` must run the SAME gate — otherwise lint reports
    // findings the repair surface will never fix.
    let rules = MarkdownRules::default();

    // Plain disable: silences the rule from the comment onward.
    let suppressed = "# Inline disable probe\n\n<!-- rumdl-disable MD009 -->\nSome text with trailing spaces   \n";
    assert!(
        findings_for(suppressed, &rules, "MD009").is_empty(),
        "a disabled rule must not be reported: {:?}",
        lint_markdown(suppressed, &rules)
    );
    // Control: the same text without the comment reports MD009.
    let plain = "# Inline disable probe\n\nSome text with trailing spaces   \n";
    assert!(
        !findings_for(plain, &rules, "MD009").is_empty(),
        "the control fixture must fire MD009"
    );

    // `disable-next-line`: only the following line is silenced.
    let next_line = "# Probe\n\n<!-- rumdl-disable-next-line MD009 -->\nfirst   \nsecond   \n";
    let findings = findings_for(next_line, &rules, "MD009");
    assert_eq!(
        findings.len(),
        1,
        "only the non-silenced line stays reportable: {findings:?}"
    );

    // disable/enable block: the enable restores reporting.
    let block = "# Probe\n\n<!-- rumdl-disable MD009 -->\nfirst   \nsecond   \n<!-- rumdl-enable MD009 -->\nthird   \n";
    let findings = findings_for(block, &rules, "MD009");
    assert_eq!(
        findings.len(),
        1,
        "the enable comment restores reporting: {findings:?}"
    );
}

/// The canonical doc shape `nask doc create` writes, enriched with the
/// canonical list / fenced block / compact table forms the tools emit.
/// Verified clean under the curated rule set (rumdl CLI 0.2.55 + in-process).
const CANONICAL_DOC: &str = "\
---
id: SCPT-tjoxqx
type: doc
title: Spot Check Doc
created: 2026-08-14T02:17:24Z
updated: 2026-08-14T02:17:24Z
description: 'One or two sentences: what this note covers and who it is for.'
date: 2026-08-14
status: draft
author: <name-or-role>
audience: <who this note is for>
tags:
- <tag>
related_issues: []
---

# Spot Check Doc

> One sentence: what this note is about and who it is for. A doc must be
> understandable without its author — write for a future reader who knows
> nothing about the context.

## Summary

The point of this note.

## Details

A canonical list:

- Item one
- Item two

A canonical fence:

```rust
let x = 1;
```

A canonical compact table:

| Name | Age |
| --- | --- |
| Alice | 30 |

## Related

<!-- - Related docs: [<related doc>](docs/<related-doc-slug>.md) — <relationship> -->

## History

- 2026-08-14T02:17:24Z created
";

/// The canonical issue shape `nask issue create` writes: `type` before
/// `title`, no body H1, and an empty `## Description` rendering three
/// consecutive blank lines (MD012 territory — stays disabled).
const CANONICAL_ISSUE: &str = "\
---
id: SCPT-wmwcmm
title: Canonical Issue
type: task
status: open
priority: PriorityUnassigned
labels: []
created_at: 2026-08-14T02:18:26Z
updated_at: 2026-08-14T02:18:26Z
---

## Description



## History
";

/// The canonical `<details>` block shape (nask's DETAILS rule validates
/// structure; MD033 stays disabled so the HTML is not flagged).
const CANONICAL_DETAILS: &str = "\
# Title

<details>
<summary>What is X?</summary>

The long answer, hidden until expanded.

</details>
";

// --- default-on rules --------------------------------------------------

#[test]
fn default_rules_fire_md040_on_language_less_fence() {
    // MD040: a fenced block without a language must fire under the
    // curated default.
    assert_default_fires("# T\n\n```\ncode here\n```\n", "MD040");
}

#[test]
fn default_rules_fire_md034_on_bare_url() {
    assert_default_fires("# T\n\nSee https://example.com/path here.\n", "MD034");
}

#[test]
fn default_rules_fire_md031_on_fence_without_surrounding_blank() {
    assert_default_fires("# T\n\nText\n```rust\nlet x = 1;\n```\n", "MD031");
}

#[test]
fn default_rules_fire_md032_on_list_without_surrounding_blank() {
    assert_default_fires("# T\n\nText\n- a\n- b\nMore\n", "MD032");
}

#[test]
fn default_rules_fire_md058_on_table_without_surrounding_blank() {
    assert_default_fires(
        "# T\n\nText\n| a | b |\n| --- | --- |\n| 1 | 2 |\nMore\n",
        "MD058",
    );
}

// --- default-on rules never in the disable list ------------------------
// (MD001 heading-skip is pinned by markdown_rules_report_heading_skip_with_position.)

#[test]
fn default_rules_fire_md014_on_command_without_output() {
    // MD014 was never disabled; `$`-prompted commands must show output.
    assert_default_fires("# T\n\n```bash\n$ nask init\n```\n", "MD014");
}

#[test]
fn default_rules_fire_md064_on_double_space_in_prose() {
    // MD064 is default-on; multiple consecutive spaces in prose fire
    // (table cells are exempt — rumdl 0.2.55).
    assert_default_fires("# T\n\nText  with double  spaces.\n", "MD064");
}

// --- curated opt-in rules ----------------------------------------------

#[test]
fn default_rules_fire_md070_on_nested_fence_collision() {
    // MD070: an outer 3-backtick fence containing a 3-backtick fence line
    // would close the block prematurely — same-length inner fences collide.
    assert_default_fires("# T\n\n```python\n```json\n{}\n```\n```\n", "MD070");
}

#[test]
fn default_rules_fire_md073_on_stale_toc_entry() {
    // MD073 validates hand-written `<!-- toc -->` blocks: an entry whose
    // heading does not exist, and a heading with no entry, both fire.
    // (nask's own auto TOC is marker-free, so canonical output is inert.)
    assert_default_fires(
        "# T\n\n<!-- toc -->\n- [Old](#old)\n<!-- tocstop -->\n\n## New heading\n\nBody.\n",
        "MD073",
    );
}

#[test]
fn default_rules_fire_md080_on_heading_anchor_collision() {
    // MD080: "Setup & Run" and "Setup  Run" both slugify to `setup--run`
    // under the GitHub anchor style — the later heading's fragment can
    // never resolve to it.
    assert_default_fires("# Setup & Run\n\nBody.\n\n# Setup  Run\n", "MD080");
}

#[test]
fn default_rules_md080_curated_levels_leave_repeatable_subsections_alone() {
    // MD080's curated config checks H1/H2 anchors only (`levels = [1, 2]`).
    // The canonical changelog shape repeats
    // `### Added` under every release and docs nest `###` subsections
    // under different `##` parents — same-slug H3s there are by design
    // (MD024's siblings-only already allows them), so they must not
    // fire. An H2-level slug collision still does.
    let rules = MarkdownRules::default();
    let changelog =
        "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- a\n\n## [0.0.1]\n\n### Added\n\n- b\n";
    let nested = "# Doc\n\n## Alpha\n\n### Summary\n\nx\n\n## Beta\n\n### Summary\n\ny\n";
    for text in [changelog, nested] {
        assert!(
            findings_for(text, &rules, "MD080").is_empty(),
            "repeatable H3 subsections must not collide under the curated levels: {text:?}"
        );
    }
    assert_default_fires("# T\n\n## Setup & Run\n\nBody.\n\n## Setup  Run\n", "MD080");
}

#[test]
fn default_rules_fire_md083_on_mojibake() {
    // MD083: Windows-1252 mojibake sequences ("â€“") are mis-encoding
    // symptoms. `ignore-code-blocks = true` is the curated default, so code
    // stays exempt while prose fires.
    assert_default_fires("# T\n\nText with mojibake: â€“ here.\n", "MD083");
}

#[test]
fn default_rules_fire_md084_on_invisible_character() {
    // MD084: zero-width characters fire under the conservative non-strict
    // default when adjacent to visible whitespace (a lone ZWSP between
    // letters is below the rule's threshold).
    assert_default_fires("# T\n\nText with zero\u{200b} width space.\n", "MD084");
}

#[test]
fn default_rules_fire_md085_on_indented_continuation() {
    // MD085: CommonMark strips leading whitespace from paragraph
    // continuation lines, so an indented continuation is invisible in the
    // render — canonical output never writes one.
    assert_default_fires(
        "# T\n\nParagraph one\n  indented continuation\n\nMore.\n",
        "MD085",
    );
}

#[test]
fn default_rules_fire_md088_on_smart_quotes() {
    // MD088 (new in rumdl 0.2.55): look-alike Unicode quotes are flagged
    // with quotes-on / dashes-off curated defaults. The nask corpus is
    // ASCII-quote clean; user copy-paste is the target.
    assert_default_fires("# T\n\nText with \u{201c}curly\u{201d} quotes.\n", "MD088");
}

#[test]
fn markdown_rules_ignore_the_comments_span() {
    // The comments span is tool-owned, not markdown structure: it is
    // masked before markdown evaluation. A body heading that duplicates a
    // document heading (MD024/MD080) or skips a level (MD001) is legal
    // hazard content, never a finding.
    let rules = MarkdownRules::default();
    let doc = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Summary\n\nsummary\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\n## Summary\n\n#### skipped level\n\noutro\n";
    let findings = lint_markdown(doc, &rules);
    assert!(
        findings.is_empty(),
        "span content is masked from markdown rules: {findings:?}"
    );
}

#[test]
fn the_comments_span_mask_is_scoped_to_span_ownership() {
    use nask_core::edit_ops::SpanOwnership;

    // A plain target owns no managed span, so its user `## Comments`
    // heading is ordinary content: a finding introduced under it stays
    // visible to the write gate.
    let rules = MarkdownRules::default();
    let text = "# Notes\n\n## Comments\n\nuser text\n## No Blank Before\n";
    let scoped = lint_markdown_scoped(text, &rules, SpanOwnership::Unowned);
    assert!(
        scoped.iter().any(|finding| finding.rule == "MD022"),
        "the plain scope lints the user section: {scoped:?}"
    );

    // The managed scope keeps masking the span region: the same heading
    // line is hazard content there and produces no finding.
    let masked = lint_markdown(text, &rules);
    assert!(
        masked.iter().all(|finding| finding.rule != "MD022"),
        "the managed mask still suppresses the span content: {masked:?}"
    );
}

#[test]
fn the_fix_pass_masks_the_comments_span_by_ownership() {
    use nask_core::edit_ops::SpanOwnership;

    let rules = MarkdownRules::default();
    let config = rumdl_lib::config::Config::default();
    let text = "# Probe\n\n## Summary\n\nbody\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n## Body heading   \n\nBody line\n- item\n\n#### comment-c1-r1\n\nBob <bob@example.com>, 2026-08-06T18:18:00Z\n\nReply.\n";

    let managed = fix_markdown_scoped(
        text,
        &rules,
        &config,
        None,
        NativeFixScope::default(),
        SpanOwnership::Managed,
    )
    .expect("managed fix pass");
    assert!(
        !managed.changed,
        "the masked span has nothing to fix: {managed:?}"
    );
    assert_eq!(managed.text, text);
    assert!(managed.fixed_rules.is_empty(), "{managed:?}");

    let unowned = fix_markdown_scoped(
        text,
        &rules,
        &config,
        None,
        NativeFixScope::default(),
        SpanOwnership::Unowned,
    )
    .expect("unowned fix pass");
    assert!(
        unowned.changed,
        "plain Markdown fixes its user Comments region: {unowned:?}"
    );
    assert_ne!(unowned.text, text);
    assert!(!unowned.fixed_rules.is_empty(), "{unowned:?}");
}

#[test]
fn fixed_rules_omit_a_rule_whose_fix_the_span_restore_discarded() {
    use nask_core::edit_ops::SpanOwnership;

    let rules = MarkdownRules::default();
    let config = rumdl_lib::config::Config::default();

    // Restored-span-only fix: MD009 fires on the visible `## Comments`
    // heading line, whose bytes the restore puts back verbatim; MD032
    // fixes the outside list. MD009 must not be reported as applied.
    let span_only = "# Probe\n\n## Summary\n\nSome text\n- item\n\n## Comments   \n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n";
    let pass = fix_markdown_scoped(
        span_only,
        &rules,
        &config,
        None,
        NativeFixScope::default(),
        SpanOwnership::Managed,
    )
    .expect("managed fix pass");
    assert!(pass.changed, "{pass:?}");
    assert!(
        pass.text.contains("## Comments   \n"),
        "the heading bytes are restored verbatim: {:?}",
        pass.text
    );
    assert!(
        pass.text.contains("Some text\n\n- item"),
        "the outside fix landed: {:?}",
        pass.text
    );
    assert_eq!(
        pass.fixed_rules,
        vec!["MD032".to_string()],
        "the discarded MD009 fix is not reported"
    );

    // Mixed case: MD009 also fixes an outside line whose change survives
    // the restore, so the rule stays reported.
    let mixed = "# Probe\n\nTrailing outside   \n\n## Summary\n\nSome text\n- item\n\n## Comments   \n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n";
    let pass = fix_markdown_scoped(
        mixed,
        &rules,
        &config,
        None,
        NativeFixScope::default(),
        SpanOwnership::Managed,
    )
    .expect("managed fix pass");
    assert!(pass.changed, "{pass:?}");
    assert!(
        pass.text.contains("## Comments   \n"),
        "the heading bytes are restored verbatim: {:?}",
        pass.text
    );
    assert!(
        !pass.text.contains("Trailing outside   "),
        "the outside MD009 fix survived: {:?}",
        pass.text
    );
    assert_eq!(
        pass.fixed_rules,
        vec!["MD009".to_string(), "MD032".to_string()],
        "a rule with a surviving fix stays reported"
    );
}

#[test]
fn the_comments_span_mask_keeps_line_numbers_outside_it() {
    // Masking replaces bytes with spaces, never merging lines: a finding
    // before the span reports its original line.
    let rules = MarkdownRules::default();
    let doc = "# T\n\ntrailing spaces   \n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nbody\n";
    let findings = lint_markdown(doc, &rules);
    let md009 = findings
        .iter()
        .find(|f| f.rule == "MD009")
        .unwrap_or_else(|| panic!("MD009 expected: {findings:?}"));
    assert_eq!(md009.line, 3, "{findings:?}");
}

#[test]
fn a_toc_link_to_the_comments_span_still_resolves() {
    // The auto-TOC emits `- [Comments](#comments)` — the span heading is
    // a served structural leaf — so the mask must not un-declare it, or
    // MD051 reports the canonical tool-written shape as dirty.
    let rules = MarkdownRules::default();
    let doc = "---\ntype: doc\ntitle: Probe\n---\n\n# Probe\n\n## Table of Contents\n\n- [Summary](#summary)\n- [Comments](#comments)\n\n## Summary\n\nsummary\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nbody\n\n</details>\n";
    let findings = lint_markdown(doc, &rules);
    assert!(
        findings.iter().all(|f| f.rule != "MD051"),
        "the `#comments` anchor must resolve under the mask: {findings:?}"
    );
}

// --- canonical output must stay clean under the whole new set ----------

#[test]
fn default_rules_canonical_doc_is_clean() {
    // The canonical doc shape (frontmatter + body H1 + sections + canonical
    // list / fenced block / compact table) must pass every newly enabled
    // rule — no false positives on tool output. Verified against the
    // rumdl CLI 0.2.55 with the same rule set.
    let rules = MarkdownRules::default();
    let findings = lint_markdown(CANONICAL_DOC, &rules);
    assert!(
        findings.is_empty(),
        "canonical doc must be clean under the curated default: {findings:?}"
    );
}

#[test]
fn default_rules_canonical_issue_is_clean() {
    // The canonical issue shape (type-before-title frontmatter, no body H1,
    // empty Description's triple blank) must pass too — the rules that
    // would fire on it (MD072, MD025, MD012) stay disabled.
    let rules = MarkdownRules::default();
    let findings = lint_markdown(CANONICAL_ISSUE, &rules);
    assert!(
        findings.is_empty(),
        "canonical issue must be clean under the curated default: {findings:?}"
    );
}

// --- canonical edge cases stay disabled ---------------------------------

#[test]
fn default_rules_keep_canonical_edge_cases_disabled() {
    // The six rules that remain in NASK_DEFAULT_DISABLE genuinely conflict
    // with the canonical format; each must stay silent on its canonical
    // edge case.
    let rules = MarkdownRules::default();
    let cases: &[(&str, &str, &str)] = &[
        (
            "# T\n\n\n\nBody\n",
            "MD012",
            "empty Description renders three consecutive blank lines",
        ),
        (
            &format!("# T\n\n{}", "x".repeat(200)),
            "MD013",
            "line length (org-wide standing disable)",
        ),
        (
            CANONICAL_DOC,
            "MD025",
            "frontmatter title + body H1 duplicate",
        ),
        (
            CANONICAL_DETAILS,
            "MD033",
            "<details>/<summary> HTML blocks",
        ),
        (
            CANONICAL_ISSUE,
            "MD072",
            "canonical frontmatter writes type before title",
        ),
        (
            "# Title\n\n## Section A\n\n## Section B\n",
            "MD082",
            "heading-only template skeleton",
        ),
    ];
    for (text, rule, why) in cases {
        let findings = findings_for(text, &rules, rule);
        assert!(
            findings.is_empty(),
            "MD{rule} must stay disabled ({why}): {findings:?}"
        );
    }
}

// --- vault rule lists stay authoritative over the curated opt-ins -------

#[test]
fn global_rule_lists_turn_curated_optins_off() {
    // `[global]` disable / extend-disable keep working for the curated
    // opt-ins: a vault that names MD070 / MD080 / MD088 in its lists must
    // not get them re-added by the curated default.
    let cases: &[(&str, &str, &str)] = &[
        (
            "[global]\ndisable = [\"MD070\"]\n",
            "MD070",
            "# T\n\n```python\n```json\n{}\n```\n```\n",
        ),
        (
            "[global]\nextend-disable = [\"MD080\"]\n",
            "MD080",
            "# Setup & Run\n\nBody.\n\n# Setup  Run\n",
        ),
        (
            "[global]\ndisable = [\"MD088\"]\n",
            "MD088",
            "# T\n\nText with \u{201c}curly\u{201d} quotes.\n",
        ),
    ];
    for (toml, rule, fixture) in cases {
        let parsed = parse_rumdl_config(toml).expect("parse");
        let rules = MarkdownRules::from_rumdl_config(&parsed);
        assert!(
            findings_for(fixture, &rules, rule).is_empty(),
            "MD{rule} must be off under {toml:?}"
        );
    }
}

#[test]
fn explicit_enable_list_without_optins_excludes_them() {
    // An explicit `[global] enable` set replaces the curated default
    // wholesale: MD070 / MD088 / MD060 are not re-added behind it.
    let parsed = parse_rumdl_config("[global]\nenable = [\"MD001\"]\n").expect("parse");
    let rules = MarkdownRules::from_rumdl_config(&parsed);
    let optin_fixtures = [
        "# T\n\n```python\n```json\n{}\n```\n```\n", // MD070
        "# T\n\nText with \u{201c}curly\u{201d} quotes.\n", // MD088
        "# T\n\n| Name  | Age |\n| --- | --- |\n| Alice | 30  |\n", // MD060
    ];
    for fixture in optin_fixtures {
        let findings = lint_markdown(fixture, &rules);
        assert!(
            findings.is_empty(),
            "nothing may fire behind an explicit enable set without the rules: {findings:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Repo `.rumdl.toml`: MD057 native source-relative resolution
// ---------------------------------------------------------------------------

/// The workspace root: `crates/nask-core/../../` from the manifest dir.
fn workspace_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

#[test]
fn repo_rumdl_config_carries_no_md057_search_paths_workaround() {
    // The canonical doc-link form is source-relative (`./name.md`,
    // `../family/page.md`), the form rumdl's MD057 resolves natively
    // against the containing file — so the repo config carries no
    // `[MD057] search-paths` fallback (a fallback would let the
    // vault-root form resolve from nested docs, against the convention).
    // This guard reads the REPO config (re-adding the section
    // reintroduces the conflict with the convention) and then exercises
    // rumdl's real MD057 rule with the default configuration: a
    // source-relative target that exists passes, a stale one fires.
    use rumdl_lib::config::MarkdownFlavor;
    use rumdl_lib::lint_context::LintContext;
    use rumdl_lib::rule::Rule;

    let repo_config = workspace_root().join(".rumdl.toml");
    let text = std::fs::read_to_string(&repo_config)
        .unwrap_or_else(|error| panic!("read {}: {error}", repo_config.display()));
    let value: toml::Value = toml::from_str(&text).expect("parse the repo .rumdl.toml");
    assert!(
        value.get("MD057").is_none(),
        "the MD057 search-paths workaround is retired; the repo config must not \
         carry an [MD057] section: {:?}",
        value.get("MD057")
    );

    // Behavioral half: run rumdl's own MD057 rule with the default config
    // over a nested source file. `cargo test` runs the binary with CWD
    // inside the workspace, so rumdl's discovered project root is the
    // repo root — the same posture as the prek hook.
    let project_root = rumdl_lib::utils::project_root::discover_project_root_from(
        &std::env::current_dir().expect("cwd"),
    );
    assert_eq!(
        project_root,
        workspace_root()
            .canonicalize()
            .expect("canonical workspace root"),
        "test premise: the discovered project root is the repo root"
    );

    let rule = rumdl_lib::rules::MD057ExistingRelativeLinks::from_config_struct(
        rumdl_lib::rules::MD057Config::default(),
    );
    let source = project_root.join("wiki/guide/__md057_probe__.md");
    let ctx = LintContext::new(
        "See [lint](../reference/lint.md) and [gone](../no-such-file-xyz.md).\n",
        MarkdownFlavor::Standard,
        Some(source),
    );
    let warnings = rule.check(&ctx).expect("MD057 check runs");
    let messages: Vec<String> = warnings
        .iter()
        .map(|warning| warning.message.clone())
        .collect();
    assert!(
        !messages.iter().any(|message| message.contains("lint.md")),
        "a source-relative link that exists must pass MD057: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("no-such-file-xyz.md")),
        "a stale source-relative link must still fire MD057: {messages:?}"
    );
}
