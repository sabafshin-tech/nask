// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Edit-ops tests: section, table, and element mutations.
//!
//! Property guarantees under test:
//! - every op output re-parses with `Document::parse`;
//! - no-op invocations return the input byte-for-byte;
//! - every error is loud: it names the op and the failing path/table.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::details::{details_add, details_edit};
use nask_core::edit_ops::{
    LinkInfo, LinkTargets, RelatedEntryKind, SectionPosition, SpanOwnership, WikilinkInfo,
    callout_add, code_block_add, link_add, link_edit, link_list, link_remove, list_item_add,
    normalize_table_delimiters, related_add, related_add_issue, related_list, related_remove,
    section_add, section_delete, section_move, section_read, table_insert_column, table_insert_row,
    table_rows, wikilink_add, wikilink_edit, wikilink_list, wikilink_remove,
};
use nask_core::line_edit::{InsertPosition, line_insert, line_remove, line_replace};
use nask_core::lint::{MarkdownRules, lint_markdown, vault_markdown_rules};
use nask_core::parse::{Document, ParseError};
use nask_core::vault::Vault;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

use std::fs;

/// Corpus of parse-safe bodies exercising every op surface. Bodies that
/// open a `---` frontmatter block without closing it cannot parse in the
/// first place and are deliberately absent.
const FIXTURES: &[&str] = &[
    "",
    "# Alpha\ncontent\n",
    "# Alpha\n\nsome\n\n## Beta\n\nmore\n",
    "# Alpha\n\nintro\n\n## Beta\n\nb1\n\n### Gamma\n\ng1\n\n## Delta\n\nd1\n",
    "# A\n## B\n### C\n#### D\n",
    "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n\n## Notes\nplain\n",
    "# Ops\n\n- one\n- two\n\n> [!NOTE]\n> hi\n\n```rust\nfn main() {}\n```\n",
    "# Links\n\nsee [[foo]] and [[bar|Bar]]\n",
    "---\n---\n# After\n\ntext\n",
    "# Last\nno newline",
    "# HR\n\n---\n\ntext\n",
];

/// Borrow a generated `Vec<String>` as `Vec<&str>` for the ops.
fn str_slice(values: &[String]) -> Vec<&str> {
    values.iter().map(String::as_str).collect()
}

/// Whether the error is one of the documented loud op failures.
const fn is_loud(error: &ParseError) -> bool {
    matches!(
        error,
        ParseError::SectionNotFound { .. }
            | ParseError::EmptySectionPath(_)
            | ParseError::TableNotFound { .. }
            | ParseError::EditFailed { .. }
    )
}

/// Assert an op result is either re-parseable output or a loud error.
fn assert_loud_or_parses(
    body: &str,
    result: Result<String, ParseError>,
) -> Result<(), TestCaseError> {
    match result {
        Ok(out) => prop_assert!(
            Document::parse(&out).is_ok(),
            "op output must re-parse; input {body:?} produced {out:?}"
        ),
        Err(error) => prop_assert!(is_loud(&error), "op must fail loudly, got: {error}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Section ops
// ---------------------------------------------------------------------------

#[test]
fn section_read_returns_exact_section_bytes() {
    let body = "# Alpha\n\nsome\n\n## Beta\n\nmore\n";
    // A section's range includes its children: `## Beta` nests under
    // `# Alpha`, so the top section spans the whole body.
    assert_eq!(
        section_read(body, &["Alpha"], SpanOwnership::Managed).expect("top section"),
        body
    );
    assert_eq!(
        section_read(body, &["Alpha", "Beta"], SpanOwnership::Managed).expect("nested section"),
        "## Beta\n\nmore\n"
    );
}

#[test]
fn section_read_first_match_wins_when_titles_repeat() {
    let body = "# X\n\nfirst\n\n# X\n\nsecond\n";
    assert_eq!(
        section_read(body, &["X"], SpanOwnership::Managed).expect("first match"),
        "# X\n\nfirst\n\n"
    );
}

#[test]
fn section_read_not_found_errors_with_path() {
    // The error names the addressable sections so the path form is
    // discoverable.
    let err =
        section_read("# A\n", &["Nope"], SpanOwnership::Managed).expect_err("missing section");
    assert!(matches!(err, ParseError::SectionNotFound { .. }));
    assert_eq!(
        err.to_string(),
        "section not found: [\"Nope\"] (addressable sections: A)"
    );
    // An empty path on the READ surface targets the doc root (see
    // section_read_empty_path_targets_the_doc_root); only mutating ops
    // reject it with EmptySectionPath.
}

#[test]
fn section_add_after_derives_child_level_and_inserts_after_section() {
    let body = "# Alpha\n\n## Beta\n\nb\n";
    // The section named by the path spans its children, so the new
    // level-2 section lands after `## Beta` as a second child of Alpha.
    let out = section_add(
        body,
        &["Alpha"],
        "### Gamma\ng\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("add succeeds");
    // The inserted block self-canonicalizes — the inserted heading
    // carries the blank line below it (MD022).
    assert_eq!(out, "# Alpha\n\n## Beta\n\nb\n\n## Gamma\n\ng\n");
    assert_eq!(
        section_read(&out, &["Alpha", "Gamma"], SpanOwnership::Managed).expect("reads back"),
        "## Gamma\n\ng\n"
    );
}

#[test]
fn section_add_after_not_found_or_empty_path_errors_loudly() {
    let body = "# Alpha\n\nx\n";
    let err = section_add(
        body,
        &["Nope"],
        "# Beta\ny\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect_err("after a missing section must error");
    assert!(matches!(err, ParseError::SectionNotFound { .. }));
    assert_eq!(
        err.to_string(),
        "section not found: [\"Nope\"] (addressable sections: Alpha)"
    );

    let err = section_add(
        "",
        &[],
        "# New\n\nbody\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect_err("after an empty path must error");
    assert!(matches!(err, ParseError::EmptySectionPath(_)));
}

#[test]
fn section_add_end_lands_before_history_with_blank_line() {
    // `--position end` on a doc with a canonical `## History` tail must
    // insert BEFORE History (History-last invariant), with a blank line
    // separating the new section from the History heading. The level is
    // predictable — with no real section before the tail (only the
    // level-1 title), the conventional content level 2 is used
    // (`title level + 1`), so `# Gamma` is normalized to `## Gamma`.
    let body = "# Alpha\n\nx\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    let out = section_add(
        body,
        &["Alpha"],
        "# Gamma\ng\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("add at end");
    let gamma_at = out.find("## Gamma").expect("new section at level 2");
    let history_at = out.find("## History").expect("history");
    assert!(
        gamma_at < history_at,
        "new section must land before ## History: {out}"
    );
    assert!(
        out.contains("\n\n## History"),
        "blank line between the new section and ## History: {out}"
    );
    assert!(
        out.contains("## Gamma\n\ng\n\n## History"),
        "the section at the end is a level-2 sibling: {out}"
    );
    assert!(
        out.ends_with("- 2026-08-01T00:00:00Z created\n"),
        "history entry stays last: {out}"
    );
}

#[test]
fn section_add_position_end_matches_the_last_section_level() {
    // position:end yields a SIBLING of the last real section —
    // `## Appendix` on a doc ending in `## Beta` stays `## Appendix`.
    let body = "# T\n\n## Alpha\n\na\n\n## Beta\n\nb\n";
    let out = section_add(
        body,
        &["T"],
        "## Appendix\n\napp\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("add at end");
    assert_eq!(
        out, "# T\n\n## Alpha\n\na\n\n## Beta\n\nb\n\n## Appendix\n\napp\n",
        "level-2 sibling at the end: {out}"
    );
    // A doc whose last section is level 3 gets a level-3 sibling.
    let deep = "# T\n\n## Alpha\n\n### Leaf\n\nx\n";
    let out = section_add(
        deep,
        &["T"],
        "### New\n\nn\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("add at end");
    assert!(
        out.ends_with("\n\n### New\n\nn\n"),
        "level follows the last section: {out}"
    );
}

#[test]
fn section_add_position_end_falls_back_to_level_two_without_sections() {
    // A doc with no H2+ content section (title + body only) normalizes
    // the new section to the conventional level 2 (`title level + 1`).
    let body = "# T\n\nintro only\n";
    let out = section_add(
        body,
        &["T"],
        "# New\n\nn\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("add at end");
    assert_eq!(
        out, "# T\n\nintro only\n\n## New\n\nn\n",
        "fallback level 2: {out}"
    );
}

#[test]
fn section_add_position_end_appends_at_document_end() {
    let body = "# Alpha\n\nx\n\n## Beta\n\ny\n";
    let out = section_add(
        body,
        &["Alpha"],
        "## Gamma\ng\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("add at end");
    // The block self-canonicalizes (MD022 blank below heading); the last
    // section (`## Beta`) is level 2, so the new section is a level-2
    // sibling.
    assert_eq!(out, "# Alpha\n\nx\n\n## Beta\n\ny\n\n## Gamma\n\ng\n");
}

#[test]
fn section_add_after_writes_blank_line_before_next_heading() {
    // A section inserted after another section must be separated from
    // the following heading by a blank line (MD022) — the tool's own
    // write must pass its own lint. The insert point is the target
    // section's end, which is the NEXT heading's start.
    let body = "# Alpha\n\nx\n\n## Beta\n\nb\n\n## Gamma\n\ng\n";
    let out = section_add(
        body,
        &["Alpha", "Beta"],
        "## Inserted\ni\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("add after");
    // No `## Inserted\n## Gamma` adjacency: a blank line must separate
    // the new section's content from the next heading.
    assert!(
        !out.contains("i\n## Gamma"),
        "no heading adjacency after insert: {out:?}"
    );
    assert!(
        out.contains("i\n\n## Gamma"),
        "blank line between inserted section and next heading: {out:?}"
    );
}

#[test]
fn section_add_renormalizes_first_heading_level_only() {
    let body = "# Alpha\n\nx\n";
    // First heading is level 4, parent is level 1 → normalized to level 2;
    // the nested `# Deep` keeps its level.
    let out = section_add(
        body,
        &["Alpha"],
        "#### Sub\n\n# Deep\n\ntext\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("add succeeds");
    assert!(out.contains("## Sub\n\n# Deep\n\ntext\n"), "got: {out}");
    assert!(
        !out.contains("#### Sub"),
        "first heading must be re-leveled: {out}"
    );
}

#[test]
fn section_add_content_without_heading_errors_loudly() {
    let err = section_add(
        "# A\n",
        &[],
        "no heading here\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect_err("content needs a heading");
    assert!(matches!(err, ParseError::EditFailed { .. }));
    assert!(err.to_string().contains("section_add"));
}

#[test]
fn section_add_keeps_frontmatter_like_prefix_parseable() {
    let body = "---\n---\n# After\n\ntext\n";
    // `# After` is the root section, so the derived level is 2.
    let out = section_add(
        body,
        &["After"],
        "# More\n\nm\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("add succeeds");
    assert_eq!(out, "---\n---\n# After\n\ntext\n\n## More\n\nm\n");
    assert!(Document::parse(&out).is_ok(), "output must re-parse");
}

#[test]
fn section_move_moves_section_with_children_after_target() {
    let body = "# A\n\n## A1\n\nx\n\n## A2\n\ny\n\n# B\n\nb\n";
    let out = section_move(body, &["A"], &["B"], SpanOwnership::Managed).expect("move succeeds");
    // The moved heading is blank-line separated from the target section's
    // content (MD022) and the document keeps exactly one trailing newline
    // (MD047).
    assert_eq!(out, "# B\n\nb\n\n# A\n\n## A1\n\nx\n\n## A2\n\ny\n");
    assert_eq!(
        section_read(&out, &["A", "A1"], SpanOwnership::Managed).expect("child moved along"),
        "## A1\n\nx\n\n"
    );
}

#[test]
fn section_move_child_after_sibling() {
    let body = "# A\n\n## A1\n\nx\n\n## A2\n\ny\n\n# B\n\nb\n";
    let out = section_move(body, &["A", "A1"], &["A", "A2"], SpanOwnership::Managed)
        .expect("move succeeds");
    assert_eq!(out, "# A\n\n## A2\n\ny\n\n## A1\n\nx\n\n# B\n\nb\n");
}

#[test]
fn section_move_after_ancestor_moves_to_section_end() {
    let body = "# A\n\n## A1\n\nx\n\n## A2\n\ny\n\n# B\n\nb\n";
    let out =
        section_move(body, &["A", "A1"], &["A"], SpanOwnership::Managed).expect("move succeeds");
    assert_eq!(out, "# A\n\n## A2\n\ny\n\n## A1\n\nx\n\n# B\n\nb\n");
}

#[test]
fn section_move_after_descendant_errors() {
    let body = "# A\n\n## A1\n\nx\n\n# B\n\nb\n";
    let err = section_move(body, &["A"], &["A", "A1"], SpanOwnership::Managed)
        .expect_err("cannot nest into itself");
    assert!(matches!(err, ParseError::EditFailed { .. }));
    assert!(err.to_string().contains("section_move"));
}

#[test]
fn section_move_same_path_is_byte_stable_noop() {
    let body = "# A\n\n## A1\n\nx\n\n# B\n\nb\n";
    let out = section_move(body, &["A"], &["A"], SpanOwnership::Managed).expect("no-op succeeds");
    assert_eq!(out, body);
}

#[test]
fn section_move_not_found_errors_with_path() {
    let body = "# A\n\nb\n";
    let err =
        section_move(body, &["Nope"], &["A"], SpanOwnership::Managed).expect_err("missing source");
    assert_eq!(
        err.to_string(),
        "section not found: [\"Nope\"] (addressable sections: A)"
    );
    let err =
        section_move(body, &["A"], &["Nope"], SpanOwnership::Managed).expect_err("missing target");
    assert_eq!(
        err.to_string(),
        "section not found: [\"Nope\"] (addressable sections: A)"
    );
}

#[test]
fn section_move_keeps_line_boundaries_when_target_has_no_trailing_newline() {
    // Moving the first section after the last one must not merge lines.
    // The moved heading gets a blank line above it (MD022), and the
    // document keeps exactly one trailing newline (MD047).
    let body = "# A\n\nx\n\n# B\ntail";
    let out = section_move(body, &["A"], &["B"], SpanOwnership::Managed).expect("move succeeds");
    assert_eq!(out, "# B\ntail\n\n# A\n\nx\n");
}

#[test]
fn section_move_keeps_the_blank_line_before_the_following_heading_in_a_single_newline_body() {
    // A body that ends with a single newline (an issue body, or a
    // history-false doc): the moved section's slice carries no trailing
    // blank there, so moving the last section after an earlier one must
    // still keep the blank line before the heading that follows it
    // (MD022) — and the document must keep exactly one trailing newline
    // (MD047).
    let body =
        "# Issue\n\n## Context\n\nintro\n\n## Acceptance\n\n- [ ] pending\n\n## Notes\n\nnotes\n";
    let out = section_move(body, &["Notes"], &["Context"], SpanOwnership::Managed)
        .expect("move succeeds");
    assert_eq!(
        out,
        "# Issue\n\n## Context\n\nintro\n\n## Notes\n\nnotes\n\n## Acceptance\n\n- [ ] pending\n"
    );
    assert_lint_clean(
        "section_move (single-newline body)",
        &out,
        &MarkdownRules::default(),
    );
}

#[test]
fn section_delete_removes_section_with_children() {
    let body = "# Alpha\n\nsome\n\n## Beta\n\nmore\n\n# Gamma\n\nend\n";
    let out =
        section_delete(body, &["Alpha", "Beta"], SpanOwnership::Managed).expect("delete succeeds");
    assert_eq!(out, "# Alpha\n\nsome\n\n# Gamma\n\nend\n");
}

#[test]
fn section_delete_last_and_only_sections() {
    let body = "# Alpha\n\nsome\n\n# Gamma\n\nend\n";
    // The blank line that preceded the deleted heading stays behind.
    assert_eq!(
        section_delete(body, &["Gamma"], SpanOwnership::Managed).expect("delete last"),
        "# Alpha\n\nsome\n\n"
    );
    assert_eq!(
        section_delete("# Only\n", &["Only"], SpanOwnership::Managed).expect("delete only"),
        ""
    );
}

#[test]
fn section_delete_not_found_errors() {
    let err =
        section_delete("# A\n", &["Nope"], SpanOwnership::Managed).expect_err("missing section");
    assert!(matches!(err, ParseError::SectionNotFound { .. }));
}

#[test]
fn section_delete_rejects_history_and_comments() {
    // Deleting the canonical tail sections silently destroys the history
    // log or comment thread (the canonical writer re-creates an empty
    // section) — the same guard `section_add` applies must reject the
    // delete loudly, at zero bytes. Docs are rooted at H2 in most
    // templates, so `## History`/`## Comments` are top-level sections
    // addressable by path. `History` takes the tail-order wording; the
    // span heading itself takes the span door on a write (the v2 span is
    // authoritative).
    let body = "## Alpha\n\nx\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  body: \"hello\"\n```\n";
    let err =
        section_delete(body, &["History"], SpanOwnership::Managed).expect_err("must be rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
    let message = err.to_string();
    assert!(message.contains("History"), "names the section: {message}");
    assert!(
        message.contains("must stay the last section"),
        "mirrors the section_add guard: {message}"
    );
    let err =
        section_delete(body, &["Comments"], SpanOwnership::Managed).expect_err("must be rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
    let message = err.to_string();
    assert!(
        message.contains("cannot write into the managed `## Comments` span")
            && message.contains("[\"Comments\"] is inside it"),
        "the span door owns the span heading on a write: {message}"
    );
    // A plain section still deletes.
    section_delete(body, &["Alpha"], SpanOwnership::Managed).expect("plain section deletes");
}

/// Fixture: a non-canonical `### Related` (the shape a hand-authored
/// body takes through `doc import`) directly under the H1 title, before a
/// canonically folded `## History` tail. The H3 section's computed end is
/// the inner `## History` heading start — inside the `<details>` block —
/// so any range splice that trusts it splits the fold.
const H3_RELATED_BEFORE_FOLDED_HISTORY: &str = "# T\n\nintro\n\n### Related\n\n- [[NASK-aaaaaa]] — related\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n</details>\n";

/// The folded block of [`H3_RELATED_BEFORE_FOLDED_HISTORY`], byte for
/// byte — the span a managed-tail-safe splice must preserve whole.
fn folded_history_block(body: &str) -> &str {
    &body[body.find("<details>").expect("fixture has a fold")..]
}

#[test]
fn section_delete_clamps_before_folded_managed_tail() {
    // An unclamped delete of the H3 section swallows the
    // fold's `<details>`/`<summary>` opener (they sit between the section
    // and the inner `## History` heading the range ends at) and leaves
    // the `</details>` closer stray; the write seam then re-folds the
    // stray and appends another closer on every following write. The
    // section range must clamp to the fold's start, keeping the managed
    // block atomic.
    let body = H3_RELATED_BEFORE_FOLDED_HISTORY;
    let out =
        section_delete(body, &["T", "Related"], SpanOwnership::Managed).expect("delete succeeds");
    let block = folded_history_block(body);
    assert_eq!(
        out,
        format!("# T\n\nintro\n\n{block}"),
        "the folded tail survives the delete byte-intact"
    );
    let scan = nask_core::details::details_blocks(&out);
    assert!(scan.stray_closes.is_empty(), "no stray closers: {scan:?}");
    assert_eq!(scan.blocks.len(), 1, "the fold stays one block");
    assert!(scan.blocks[0].closed, "the fold stays closed: {scan:?}");
}

#[test]
fn section_delete_clamps_nested_h3_related_before_folded_tail() {
    // The exact imported shape: the H3 Related nests under an
    // H2 (`## Over`), and the next same-or-higher-level heading is still
    // the inner `## History` inside the fold. Deleting by the nested path
    // must not split the block either.
    let body = "# T\n\nintro\n\n## Over\n\ntext\n\n### Related\n\n- [[NASK-aaaaaa]] — related\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n</details>\n";
    let out = section_delete(body, &["T", "Over", "Related"], SpanOwnership::Managed)
        .expect("delete succeeds");
    let block = folded_history_block(body);
    assert_eq!(
        out,
        format!("# T\n\nintro\n\n## Over\n\ntext\n\n{block}"),
        "the folded tail survives the delete byte-intact"
    );
    let scan = nask_core::details::details_blocks(&out);
    assert!(scan.stray_closes.is_empty(), "no stray closers: {scan:?}");
    assert_eq!(scan.blocks.len(), 1, "the fold stays one block");
    assert!(scan.blocks[0].closed, "the fold stays closed: {scan:?}");
}

#[test]
fn section_delete_keeps_folded_tail_intact_before_h2_section() {
    // The canonical-level sibling: a managed `## Related` (H2) before the
    // folded tail computes its end at the inner `## History` heading too
    // (same level, first heading after). The clamp applies at every level.
    let body = "# T\n\nintro\n\n## Related\n\n- [[NASK-aaaaaa]] — related\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n</details>\n";
    let out =
        section_delete(body, &["T", "Related"], SpanOwnership::Managed).expect("delete succeeds");
    let block = folded_history_block(body);
    assert_eq!(
        out,
        format!("# T\n\nintro\n\n{block}"),
        "the folded tail survives the delete byte-intact"
    );
    let scan = nask_core::details::details_blocks(&out);
    assert!(scan.stray_closes.is_empty(), "no stray closers: {scan:?}");
    assert!(scan.blocks[0].closed, "the fold stays closed: {scan:?}");
}

#[test]
fn section_move_keeps_folded_tail_intact() {
    // A move whose target section precedes the fold computes
    // its insert point at the inner `## History` heading — an unclamped
    // splice drops the moved section between `<summary>` and the heading,
    // splitting the block. The clamp keeps the move outside the fold.
    let body = "# T\n\nintro\n\n## A\n\na\n\n## Over\n\nx\n\n### Related\n\n- r\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n</details>\n";
    let out = section_move(body, &["T", "A"], &["T", "Over"], SpanOwnership::Managed)
        .expect("move succeeds");
    let block = folded_history_block(body);
    assert!(
        out.ends_with(block),
        "the folded tail stays byte-intact and last: {out:?}"
    );
    let scan = nask_core::details::details_blocks(&out);
    assert!(scan.stray_closes.is_empty(), "no stray closers: {scan:?}");
    assert!(scan.blocks[0].closed, "the fold stays closed: {scan:?}");
    let a_at = out.find("## A").expect("moved section present");
    let over_at = out.find("## Over").expect("target section present");
    assert!(over_at < a_at, "A follows Over: {out:?}");
}

#[test]
fn section_move_rejects_managed_tail_targets() {
    // `section_move` mirrors the guard `section_add` (after-branch) and
    // `section_delete` apply. Moving another section after `## History`
    // would leave the managed tail non-last (a HISTORY warning alone);
    // moving `## History` itself displaces the tail. Both `from` and `to`
    // paths naming the tail are rejected upfront with the typed guard.
    let bare = "# T\n\nintro\n\n## Alpha\n\na\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    // `to` names the managed tail: the moved section would land after it.
    let err = section_move(
        bare,
        &["T", "Alpha"],
        &["T", "History"],
        SpanOwnership::Managed,
    )
    .expect_err("moving after the tail is rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
    assert!(
        err.to_string().contains("must stay the last section"),
        "mirrors the sibling guards: {err}"
    );
    // `from` names the managed tail: the move displaces the tail section.
    let err = section_move(
        bare,
        &["T", "History"],
        &["T", "Alpha"],
        SpanOwnership::Managed,
    )
    .expect_err("moving the tail itself is rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
    assert!(
        err.to_string().contains("must stay the last section"),
        "mirrors the sibling guards: {err}"
    );
    // Comments is guarded the same way.
    let comments = "# T\n\nintro\n\n## Alpha\n\na\n\n## Comments\n\n```yaml\n[]\n```\n";
    let err = section_move(
        comments,
        &["T", "Alpha"],
        &["T", "Comments"],
        SpanOwnership::Managed,
    )
    .expect_err("moving after Comments is rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
    // A folded tail is guarded by the same typed guard — not left to the
    // write seam's post-hoc fold-damage rejection.
    let folded = "# T\n\nintro\n\n## Alpha\n\na\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n</details>\n";
    let err = section_move(
        folded,
        &["T", "Alpha"],
        &["T", "History"],
        SpanOwnership::Managed,
    )
    .expect_err("folded to-tail move is rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
    let err = section_move(
        folded,
        &["T", "History"],
        &["T", "Alpha"],
        SpanOwnership::Managed,
    )
    .expect_err("folded from-tail move is rejected");
    assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");

    // A plain move still moves — the guard does not over-block.
    let plain =
        "# T\n\n## Alpha\n\na\n\n## Beta\n\nb\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    let out = section_move(
        plain,
        &["T", "Alpha"],
        &["T", "Beta"],
        SpanOwnership::Managed,
    )
    .expect("plain move");
    let alpha_at = out.find("## Alpha").expect("moved section present");
    let beta_at = out.find("## Beta").expect("target section present");
    assert!(beta_at < alpha_at, "Alpha follows Beta: {out:?}");
}

#[test]
fn section_ops_take_the_span_door_before_resolution() {
    // The span door is authoritative on the section family: a path
    // naming the managed `## Comments` span and continuing into it — a
    // nonexistent element id included — or the span heading itself
    // refuses before any section resolution. The resolver's
    // `section not found` enumeration (which would even advertise
    // span-interior headings as addressable) and the tail-order wording
    // never surface for a span path.
    let body = "# T\n\nintro\n\n## Summary\n\nsummary\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\n## Body heading one\n\noutro\n\n### comment-c2\n\nA <a@example.com>, 2026-08-01T00:00:01Z\n\nsecond\n";
    let continuing: &[&str] = &["Comments", "comment-c9"];
    let heading_only: &[&str] = &["Comments"];
    for path in [continuing, heading_only] {
        let door =
            format!("cannot write into the managed `## Comments` span: {path:?} is inside it");
        let refusals = [
            section_add(
                body,
                path,
                "## New bit",
                SectionPosition::After,
                SpanOwnership::Managed,
            )
            .expect_err("add"),
            section_move(body, path, &["Summary"], SpanOwnership::Managed).expect_err("move from"),
            section_move(body, &["Summary"], path, SpanOwnership::Managed).expect_err("move to"),
            section_delete(body, path, SpanOwnership::Managed).expect_err("delete"),
        ];
        for err in refusals {
            assert!(matches!(err, ParseError::EditFailed { .. }), "got {err:?}");
            let message = err.to_string();
            assert!(
                message.contains(&door),
                "the door names the path {path:?}: {message}"
            );
            assert!(
                !message.contains("section not found")
                    && !message.contains("must stay the last section"),
                "no pre-door shape leaks for {path:?}: {message}"
            );
        }
    }
}

#[test]
fn section_add_end_clamps_before_folded_managed_tail() {
    // The `end` clamp must anchor at the fold's `<details>`
    // start, never at the inner `## History` heading — an insertion
    // there lands after `<summary>` and splits the block (opener above,
    // History heading inside), which the write seam's unfold/re-fold
    // cycle then churns on every write.
    let body = H3_RELATED_BEFORE_FOLDED_HISTORY;
    let out = section_add(
        body,
        &["T"],
        "## App\n\napp\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("add at end");
    let app_at = out.find("App\n\napp").expect("new section present");
    let details_at = out.find("<details>").expect("fold present");
    let related_at = out.find("### Related").expect("related section present");
    assert!(
        related_at < app_at && app_at < details_at,
        "the new section lands between Related and the fold: {out:?}"
    );
    let block = folded_history_block(body);
    assert!(
        out.ends_with(block),
        "the folded tail stays byte-intact and last: {out:?}"
    );
    let scan = nask_core::details::details_blocks(&out);
    assert!(scan.stray_closes.is_empty(), "no stray closers: {scan:?}");
    assert!(scan.blocks[0].closed, "the fold stays closed: {scan:?}");
}

// ---------------------------------------------------------------------------
// Table ops
// ---------------------------------------------------------------------------

const TABLE_BODY: &str = "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n";

#[test]
fn table_rows_parses_header_and_data() {
    assert_eq!(
        table_rows(TABLE_BODY, &["Report"], SpanOwnership::Managed).expect("rows parse"),
        vec![
            vec!["Name".to_string(), "Qty".to_string()],
            vec!["a".to_string(), "1".to_string()],
            vec!["b".to_string(), "2".to_string()],
        ]
    );
}

#[test]
fn table_rows_without_outer_pipes() {
    let body = "# T\n\na | b\n--- | ---\n1 | 2\n";
    assert_eq!(
        table_rows(body, &["T"], SpanOwnership::Managed).expect("rows parse"),
        vec![
            vec!["a".to_string(), "b".to_string()],
            vec!["1".to_string(), "2".to_string()],
        ]
    );
}

#[test]
fn table_rows_handles_escaped_pipes_and_empty_cells() {
    let body = "# T\n\n| a\\|b | c |\n| --- | --- |\n| x\\|y | z |\n";
    assert_eq!(
        table_rows(body, &["T"], SpanOwnership::Managed).expect("rows parse"),
        vec![
            vec!["a|b".to_string(), "c".to_string()],
            vec!["x|y".to_string(), "z".to_string()],
        ]
    );
    let body = "# T\n\n| a |  |\n| --- | --- |\n| 1 | |\n";
    assert_eq!(
        table_rows(body, &["T"], SpanOwnership::Managed).expect("rows parse"),
        vec![
            vec!["a".to_string(), String::new()],
            vec!["1".to_string(), String::new()],
        ]
    );
}

#[test]
fn table_rows_errors_loudly() {
    let err =
        table_rows(TABLE_BODY, &["Nope"], SpanOwnership::Managed).expect_err("missing section");
    assert!(matches!(err, ParseError::SectionNotFound { .. }));
    let err =
        table_rows("# Notes\n\nplain\n", &["Notes"], SpanOwnership::Managed).expect_err("no table");
    assert!(matches!(err, ParseError::TableNotFound { .. }));
    assert!(err.to_string().contains("Notes"));
}

#[test]
fn table_insert_row_appends_and_rerenders_compactly() {
    // Rows are re-rendered compact (single spaces, no width padding) —
    // the MD060 compact target shape.
    let out = table_insert_row(
        TABLE_BODY,
        &["Report"],
        &["c", "10"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    assert_eq!(
        out,
        "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n| c | 10 |\n"
    );
    assert!(Document::parse(&out).is_ok(), "output must re-parse");
}

#[test]
fn table_insert_row_keeps_alignment_invariant() {
    let out = table_insert_row(
        TABLE_BODY,
        &["Report"],
        &["c", "10"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    let rows = table_rows(&out, &["Report"], SpanOwnership::Managed).expect("output re-parses");
    for row in &rows {
        assert_eq!(row.len(), 2, "every row must have the same cell count");
    }
}

#[test]
fn table_insert_row_duplicate_of_last_row_is_byte_stable_noop() {
    let out = table_insert_row(TABLE_BODY, &["Report"], &["b", "2"], SpanOwnership::Managed)
        .expect("no-op succeeds");
    assert_eq!(out, TABLE_BODY);
}

#[test]
fn table_insert_row_cell_count_mismatch_errors() {
    for row in [&["x"][..], &["x", "y", "z"][..], &[][..]] {
        let err = table_insert_row(TABLE_BODY, &["Report"], row, SpanOwnership::Managed)
            .expect_err("mismatched row");
        assert!(matches!(err, ParseError::EditFailed { .. }));
        assert!(err.to_string().contains("table_insert_row"));
    }
}

#[test]
fn table_insert_column_extends_header_delimiter_and_rows() {
    let out = table_insert_column(
        TABLE_BODY,
        &["Report"],
        "Status",
        &["ok", "done"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    assert_eq!(
        out,
        "# Report\n\n| Name | Qty | Status |\n| --- | --- | --- |\n| a | 1 | ok |\n| b | 2 | done |\n"
    );
    let rows = table_rows(&out, &["Report"], SpanOwnership::Managed).expect("output re-parses");
    for row in &rows {
        assert_eq!(row.len(), 3, "every row must have the same cell count");
    }
}

#[test]
fn table_rerender_is_compact_for_wide_cells() {
    // Cells are re-rendered with the MD060-compact shape — every cell
    // trimmed, one space each side, no width computation (no
    // display-width padding for CJK or emoji). Round-trip cell content
    // is unchanged.
    let body = "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n";
    let out = table_insert_row(body, &["Report"], &["日本語", "2"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out,
        "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| 日本語 | 2 |\n"
    );
    // Round-trip: the compact table still parses back to the same cells.
    let rows = table_rows(&out, &["Report"], SpanOwnership::Managed).expect("output re-parses");
    assert_eq!(
        rows,
        vec![
            vec!["Name".to_string(), "Qty".to_string()],
            vec!["a".to_string(), "1".to_string()],
            vec!["日本語".to_string(), "2".to_string()],
        ]
    );
}

#[test]
fn table_rerender_is_compact_for_emoji() {
    let body = "# T\n\n| Icon | Note |\n| --- | --- |\n| x | go |\n";
    let out = table_insert_row(body, &["T"], &["🚀", "launch"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out,
        "# T\n\n| Icon | Note |\n| --- | --- |\n| x | go |\n| 🚀 | launch |\n"
    );
    let rows = table_rows(&out, &["T"], SpanOwnership::Managed).expect("output re-parses");
    assert_eq!(
        rows.last().expect("inserted row"),
        &vec!["🚀".to_string(), "launch".to_string()]
    );
}

// ---------------------------------------------------------------------------
// Table separator normalization: delimiter cells are exactly
// `---` (three hyphens), never width-padded; alignment colons preserved.
// ---------------------------------------------------------------------------

#[test]
fn table_insert_row_delimiter_is_exactly_three_hyphens() {
    // Re-rendering must not width-pad the delimiter row — every
    // delimiter cell is exactly `---`; rows are compact, never
    // width-padded either.
    let out = table_insert_row(
        TABLE_BODY,
        &["Report"],
        &["c", "10"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    assert_eq!(
        out,
        "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n| c | 10 |\n"
    );
    assert!(Document::parse(&out).is_ok(), "output must re-parse");
}

#[test]
fn table_insert_row_keeps_alignment_markers_with_exactly_three_hyphens() {
    // `:---`, `:---:`, `---:` keep their colons and exactly three
    // hyphens through a re-render (no width padding).
    let body = "# T\n\n| L | C | R |\n| :--- | :---: | ---: |\n| a | b | c |\n";
    let out = table_insert_row(
        body,
        &["T"],
        &["wide cell", "x", "y"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    assert_eq!(
        out,
        "# T\n\n| L | C | R |\n| :--- | :---: | ---: |\n| a | b | c |\n| wide cell | x | y |\n"
    );
}

#[test]
fn table_insert_column_delimiter_is_exactly_three_hyphens() {
    let out = table_insert_column(
        TABLE_BODY,
        &["Report"],
        "Status",
        &["ok", "done"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    assert_eq!(
        out,
        "# Report\n\n| Name | Qty | Status |\n| --- | --- | --- |\n| a | 1 | ok |\n| b | 2 | done |\n"
    );
    let rows = table_rows(&out, &["Report"], SpanOwnership::Managed).expect("output re-parses");
    for row in &rows {
        assert_eq!(row.len(), 3, "every row must have the same cell count");
    }
}

#[test]
fn table_insert_column_preserves_existing_alignment_markers() {
    // The new column's delimiter is exactly `---` and the
    // existing `:---` / `---:` markers are untouched (no min-1 dash pad).
    let body = "# T\n\n| L | R |\n| :--- | ---: |\n| a | b |\n";
    let out = table_insert_column(body, &["T"], "M", &["x"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out,
        "# T\n\n| L | R | M |\n| :--- | ---: | --- |\n| a | b | x |\n"
    );
}

#[test]
fn table_ops_normalize_overlong_delimiter_cells() {
    // A hand-written over-long separator (`| ----- |`) is
    // normalized to exactly `---` when a table op re-renders the table.
    let body = "# T\n\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n";
    let out = table_insert_row(body, &["T"], &["b", "2"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out,
        "# T\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n"
    );
    let out = table_insert_column(body, &["T"], "S", &["x"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out,
        "# T\n\n| Name | Qty | S |\n| --- | --- | --- |\n| a | 1 | x |\n"
    );
}

#[test]
fn normalize_table_delimiters_rewrites_only_overlong_cells() {
    // The row following an over-long delimiter must never merge into it
    // (a delimiter-range offset hazard). Over-long cells are clamped;
    // clean cells stay verbatim.
    let body = "# T\n\n| a | b |\n| ----- | :---: |\n| 1 | 2 |\n";
    assert_eq!(
        normalize_table_delimiters(body),
        "# T\n\n| a | b |\n| --- | :---: |\n| 1 | 2 |\n"
    );
    // Outer-pipe-less tables keep their shape.
    let body = "# T\n\na | b\n----- | -----\n1 | 2\n";
    assert_eq!(
        normalize_table_delimiters(body),
        "# T\n\na | b\n--- | ---\n1 | 2\n"
    );
    // A canonical body is byte-identical.
    let clean = "# T\n\n| a | b |\n| --- | ---: |\n| 1 | 2 |\n";
    assert_eq!(normalize_table_delimiters(clean), clean);
    // Tables inside fenced code blocks are untouched.
    let fenced = "# T\n\n```md\n| a | b |\n| ----- | --- |\n```\n";
    assert_eq!(normalize_table_delimiters(fenced), fenced);
}

#[test]
fn normalize_table_delimiters_ignores_html_commented_tables() {
    // A commented-out table example inside
    // `<!-- -->` is not a live table — its over-long delimiters must
    // not be rewritten on doc writes. The comment stays byte-identical.
    let body = "# T\n\n<!--\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n-->\n";
    assert_eq!(normalize_table_delimiters(body), body);
    // A live table next to the comment still normalizes; the comment
    // content stays verbatim.
    let mixed =
        "# T\n\n| a | b |\n| ----- | --- |\n| 1 | 2 |\n\n<!--\n| x |\n| ----- |\n| 1 |\n-->\n";
    assert_eq!(
        normalize_table_delimiters(mixed),
        "# T\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n<!--\n| x |\n| ----- |\n| 1 |\n-->\n"
    );
}

#[test]
fn table_with_mismatched_delimiter_is_not_a_table() {
    // A delimiter row whose cell count differs from the header is
    // malformed GFM — the pair must not parse as a table, and ops on the
    // section report TableNotFound loudly.
    for body in [
        "# T\n\n| a | b |\n| --- |\n| 1 | 2 |\n",
        "# T\n\n| a | b |\n| --- | --- | --- |\n| 1 | 2 |\n",
    ] {
        let err = table_rows(body, &["T"], SpanOwnership::Managed).expect_err("malformed table");
        assert!(matches!(err, ParseError::TableNotFound { .. }), "{err}");
        assert!(matches!(
            table_insert_row(body, &["T"], &["x", "y"], SpanOwnership::Managed)
                .expect_err("malformed table"),
            ParseError::TableNotFound { .. }
        ));
    }
}

#[test]
fn table_insert_column_duplicate_header_is_byte_stable_noop() {
    let out = table_insert_column(
        TABLE_BODY,
        &["Report"],
        "Name",
        &["x", "y"],
        SpanOwnership::Managed,
    )
    .expect("no-op succeeds");
    assert_eq!(out, TABLE_BODY);
}

#[test]
fn table_insert_column_value_count_mismatch_errors() {
    let err = table_insert_column(
        TABLE_BODY,
        &["Report"],
        "Status",
        &["only-one"],
        SpanOwnership::Managed,
    )
    .expect_err("mismatched values");
    assert!(matches!(err, ParseError::EditFailed { .. }));
    assert!(err.to_string().contains("table_insert_column"));
}

#[test]
fn table_insert_column_on_table_without_data_rows() {
    // A header-only table's delimiter is exactly `---` per cell (no
    // min-1 dash pad).
    let body = "# Notes\n\n| a | b |\n| --- | --- |\n";
    let out = table_insert_column(body, &["Notes"], "c", &[], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(out, "# Notes\n\n| a | b | c |\n| --- | --- | --- |\n");
}

#[test]
fn table_insert_column_escapes_pipes_in_new_cells() {
    let out = table_insert_column(
        TABLE_BODY,
        &["Report"],
        "a|b",
        &["x|y", "1"],
        SpanOwnership::Managed,
    )
    .expect("insert succeeds");
    assert!(out.contains("| a\\|b |"), "header must escape pipes: {out}");
    assert!(out.contains("| x\\|y |"), "cells must escape pipes: {out}");
}

// ---------------------------------------------------------------------------
// MD060 compact writer: table ops re-render rows with single-space
// cells (no width padding) — the target shape of the MD060 compact lint
// rule, which nask lint enables by default.
// ---------------------------------------------------------------------------

#[test]
fn table_ops_rerender_is_md060_compact_clean() {
    // MD060 compact flags padded (aligned) rows. The table writer must
    // emit single-space rows so nask's own output passes nask lint.
    // Delimiter cells stay exactly `---` with alignment colons preserved —
    // also MD060-compact-clean.
    let body = "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n";
    let out = table_insert_row(body, &["Report"], &["日本語", "2"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out, "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| 日本語 | 2 |\n",
        "rows must be compact (no width padding): {out:?}"
    );
    let out = table_insert_column(body, &["Report"], "S", &["x"], SpanOwnership::Managed)
        .expect("insert succeeds");
    assert_eq!(
        out, "# Report\n\n| Name | Qty | S |\n| --- | --- | --- |\n| a | 1 | x |\n",
        "rows must be compact (no width padding): {out:?}"
    );
    let rules = MarkdownRules::default();
    for rendered in [
        table_insert_row(body, &["Report"], &["日本語", "2"], SpanOwnership::Managed)
            .expect("insert succeeds"),
        table_insert_column(body, &["Report"], "S", &["x"], SpanOwnership::Managed)
            .expect("insert succeeds"),
        table_insert_row(body, &["Report"], &["a", "1"], SpanOwnership::Managed)
            .expect("no-op succeeds"),
    ] {
        let findings = lint_markdown(&rendered, &rules)
            .into_iter()
            .filter(|finding| finding.rule == "MD060")
            .collect::<Vec<_>>();
        assert!(
            findings.is_empty(),
            "table op output must be MD060-clean: {findings:?}\n{rendered}"
        );
    }
}

// ---------------------------------------------------------------------------
// Element ops
// ---------------------------------------------------------------------------

#[test]
fn list_item_add_appends_to_last_list() {
    let body = "# Ops\n\n- one\n- two\n";
    let out = list_item_add(body, &["Ops"], "three", "-", SpanOwnership::Managed)
        .expect("append succeeds");
    assert_eq!(out, "# Ops\n\n- one\n- two\n- three\n");
}

#[test]
fn list_item_add_numbered_bullet() {
    let body = "# Ops\n\n1. one\n2. two\n";
    let out = list_item_add(body, &["Ops"], "three", "3.", SpanOwnership::Managed)
        .expect("append succeeds");
    assert_eq!(out, "# Ops\n\n1. one\n2. two\n3. three\n");
}

#[test]
fn list_item_add_unordered_bullet_onto_ordered_run_starts_fresh_list() {
    // The list-kind seam — a `-` marker appended onto an ordered run is a
    // DIFFERENT list (MD032), so the op starts a fresh list separated by a
    // blank line instead of gluing the marker onto the `1.` run.
    let body = "# Ops\n\n1. one\n2. two\n";
    let out = list_item_add(body, &["Ops"], "item", "-", SpanOwnership::Managed)
        .expect("append succeeds");
    assert_eq!(out, "# Ops\n\n1. one\n2. two\n\n- item\n");
}

#[test]
fn list_item_add_ordered_bullet_onto_unordered_run_starts_fresh_list() {
    // The reverse direction — a numbered marker appended onto an unordered
    // run. `is_ordered_list_line` must bang-match the `-` line
    // (digits == 0 → false) so the kind change fires the blank-line
    // separator.
    let body = "# Ops\n\n- a\n- b\n";
    let out = list_item_add(body, &["Ops"], "first", "1.", SpanOwnership::Managed)
        .expect("append succeeds");
    assert_eq!(out, "# Ops\n\n- a\n- b\n\n1. first\n");
}

#[test]
fn list_item_add_mixed_kind_is_md032_clean_under_vault_rules() {
    // The seam keeps the universal lint gate (MD032) from rejecting
    // mixed-kind adds — both mixed outputs must be MD032-clean under the
    // rules a vault actually loads (`vault_markdown_rules`), not just
    // under hand-picked ones.
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-editops-listkind-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = Vault::init(&dir, "NASK").expect("vault init");
    let rules = vault_markdown_rules(&vault);
    for out in [
        list_item_add(
            "# Ops\n\n1. one\n2. two\n",
            &["Ops"],
            "item",
            "-",
            SpanOwnership::Managed,
        )
        .expect("mixed add"),
        list_item_add(
            "# Ops\n\n- a\n- b\n",
            &["Ops"],
            "first",
            "1.",
            SpanOwnership::Managed,
        )
        .expect("mixed add"),
    ] {
        let findings = lint_markdown(&out, &rules)
            .into_iter()
            .filter(|finding| finding.rule == "MD032")
            .collect::<Vec<_>>();
        assert!(
            findings.is_empty(),
            "mixed-kind add output must be MD032-clean: {findings:?}\n{out}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn list_item_add_starts_new_list_when_section_has_none() {
    let body = "# Ops\n\nplain text\n";
    let out = list_item_add(body, &["Ops"], "item", "-", SpanOwnership::Managed).expect("new list");
    assert_eq!(out, "# Ops\n\nplain text\n\n- item\n");
}

#[test]
fn list_item_add_in_empty_section() {
    let body = "# Empty\n";
    let out =
        list_item_add(body, &["Empty"], "item", "*", SpanOwnership::Managed).expect("new list");
    assert_eq!(out, "# Empty\n\n* item\n");
}

#[test]
fn list_item_add_invalid_arguments_error() {
    let body = "# Ops\n\n- one\n";
    for (item, bullet) in [("", "-"), ("a\nb", "-"), ("item", ""), ("item", "x.")] {
        let err = list_item_add(body, &["Ops"], item, bullet, SpanOwnership::Managed)
            .expect_err("invalid args");
        assert!(matches!(err, ParseError::EditFailed { .. }));
        assert!(err.to_string().contains("list_item_add"));
    }
}

#[test]
fn callout_add_doc_multiline() {
    let body = "# Ops\n\ntext\n";
    let out = callout_add(
        body,
        &["Ops"],
        "NOTE",
        "hello\nworld",
        SpanOwnership::Managed,
    )
    .expect("callout");
    assert_eq!(out, "# Ops\n\ntext\n\n> [!NOTE]\n> hello\n> world\n");
}

#[test]
fn callout_add_kind_is_case_insensitive_and_blank_lines_become_plain_quotes() {
    let body = "# Ops\n\n";
    let out =
        callout_add(body, &["Ops"], "warning", "a\n\nb", SpanOwnership::Managed).expect("callout");
    assert_eq!(out, "# Ops\n\n> [!WARNING]\n> a\n>\n> b\n");
}

#[test]
fn callout_add_rejects_unknown_kind() {
    let err = callout_add("# Ops\n", &["Ops"], "INFO", "hi", SpanOwnership::Managed)
        .expect_err("unknown kind");
    assert!(matches!(err, ParseError::EditFailed { .. }));
    assert!(err.to_string().contains("callout_add"));
    assert!(err.to_string().contains("INFO"));
}

#[test]
fn callout_add_appends_at_end_of_section_not_document() {
    let body = "# A\n\nx\n\n# B\n\ny\n";
    let out = callout_add(body, &["A"], "NOTE", "hi", SpanOwnership::Managed).expect("callout");
    // The callout keeps a blank line before the next heading (MD022) —
    // the block never merges into the heading.
    assert_eq!(out, "# A\n\nx\n\n> [!NOTE]\n> hi\n\n# B\n\ny\n");
}

#[test]
fn code_block_add_basic() {
    let body = "# Ops\n\n";
    let out = code_block_add(
        body,
        &["Ops"],
        "rust",
        "fn main() {}",
        SpanOwnership::Managed,
    )
    .expect("code block");
    assert_eq!(out, "# Ops\n\n```rust\nfn main() {}\n```\n");
}

#[test]
fn code_block_add_widens_fence_when_code_contains_backticks() {
    let body = "# Ops\n\n";
    let out = code_block_add(body, &["Ops"], "text", "x ``` y", SpanOwnership::Managed)
        .expect("code block");
    assert_eq!(out, "# Ops\n\n````text\nx ``` y\n````\n");
}

#[test]
fn code_block_add_requires_nonempty_language() {
    // An empty language errors loudly, naming the MD040 language
    // requirement and listing nask's curated language list with `text`
    // for plain text.
    let body = "# Ops\n\n";
    for language in ["", " ", "\t"] {
        let err = code_block_add(body, &["Ops"], language, "x", SpanOwnership::Managed)
            .expect_err("empty language");
        assert!(matches!(err, ParseError::EditFailed { .. }));
        let message = err.to_string();
        assert!(
            message.contains("MD040"),
            "must name the MD040 rule: {message}"
        );
        assert!(
            message.contains("rust"),
            "must list the curated languages: {message}"
        );
        assert!(message.contains("text"), "must suggest `text`: {message}");
    }
    // A valid language still writes a language-bearing fence (MD040).
    let out = code_block_add(
        body,
        &["Ops"],
        "rust",
        "fn main() {}",
        SpanOwnership::Managed,
    )
    .expect("rust block");
    assert_eq!(out, "# Ops\n\n```rust\nfn main() {}\n```\n");
}

#[test]
fn code_block_add_widens_fence_past_embedded_backtick_runs() {
    // A backtick run at or past the fence length inside the code must never
    // collide with the fence (MD070) — the writer widens the fence and the
    // output re-parses with the block intact.
    let body = "# Ops\n\n";
    let code = "let a = ``; // two ticks\nlet b = ```; // three ticks\n";
    let out =
        code_block_add(body, &["Ops"], "rust", code, SpanOwnership::Managed).expect("code block");
    assert_eq!(out, format!("# Ops\n\n````rust\n{code}````\n"));
    assert!(Document::parse(&out).is_ok(), "output must re-parse");
    let blocks = nask_core::codeblock::codeblocks(&out);
    assert_eq!(blocks.len(), 1, "no fence collision: {out}");
    assert_eq!(blocks[0].lang, "rust");
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "code block output must lint clean: {findings:?}\n{out}"
    );
}

#[test]
fn list_item_add_new_list_is_blank_line_clean() {
    // A new list is preceded by exactly one blank line (MD032), and keeps
    // one after it when a heading follows (MD032 + MD022).
    let rules = MarkdownRules::default();
    let rendered = [
        list_item_add(
            "# Ops\n\nplain text\n",
            &["Ops"],
            "item",
            "-",
            SpanOwnership::Managed,
        )
        .expect("new list"),
        list_item_add(
            "# Ops\n\nplain text\n\n# Next\n",
            &["Ops"],
            "item",
            "-",
            SpanOwnership::Managed,
        )
        .expect("new list before heading"),
    ];
    assert_eq!(rendered[0], "# Ops\n\nplain text\n\n- item\n");
    assert_eq!(
        rendered[1], "# Ops\n\nplain text\n\n- item\n\n# Next\n",
        "the list keeps a blank line before the heading: {:?}",
        rendered[1]
    );
    for out in rendered {
        let findings = lint_markdown(&out, &rules);
        let md = findings
            .iter()
            .filter(|finding| finding.rule.starts_with("MD0"))
            .count();
        assert_eq!(md, 0, "list output must lint clean: {findings:?}\n{out}");
    }
}

#[test]
fn table_insert_ops_keep_one_blank_line_around_table() {
    // The splice keeps exactly one blank line before and after the table
    // (MD058) — the table never merges into prose or a heading.
    let body = "# Report\n\nintro\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n\nconclusion\n";
    let rules = MarkdownRules::default();
    let row = table_insert_row(body, &["Report"], &["b", "2"], SpanOwnership::Managed)
        .expect("insert row");
    assert_eq!(
        row,
        "# Report\n\nintro\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n\nconclusion\n"
    );
    let column = table_insert_column(body, &["Report"], "S", &["x"], SpanOwnership::Managed)
        .expect("insert column");
    assert_eq!(
        column,
        "# Report\n\nintro\n\n| Name | Qty | S |\n| --- | --- | --- |\n| a | 1 | x |\n\nconclusion\n"
    );
    for rendered in [&row, &column] {
        let findings = lint_markdown(rendered, &rules);
        let md = findings
            .iter()
            .filter(|finding| finding.rule.starts_with("MD0"))
            .count();
        assert_eq!(
            md, 0,
            "table op output must lint clean: {findings:?}\n{rendered}"
        );
    }
}

#[test]
fn section_add_with_table_keeps_md058_clean_boundaries() {
    // The table "create path": a section whose content carries a table
    // lands with one blank line before and after the table (MD058).
    let body = "# Alpha\n\nintro\n\n# Gamma\n\nend\n";
    let out = section_add(
        body,
        &["Alpha"],
        "## Data\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(
        out,
        "# Alpha\n\nintro\n\n## Data\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n\n# Gamma\n\nend\n"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "section_add table output must lint clean: {findings:?}\n{out}"
    );
}

#[test]
fn section_move_and_delete_keep_blank_line_hygiene() {
    // Section ops must not leave a fence/list/table orphaned against
    // adjacent prose — the moved section keeps its internal blank-line
    // separation and its heading gets one above it (MD022).
    let body = "# A\n\nintro\n\n## Data\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n\n# B\n\n```rust\nfn main() {}\n```\n\n- one\n";
    let out =
        section_move(body, &["A", "Data"], &["B"], SpanOwnership::Managed).expect("move succeeds");
    assert_eq!(
        out,
        "# A\n\nintro\n\n# B\n\n```rust\nfn main() {}\n```\n\n- one\n\n## Data\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "section_move output must lint clean: {findings:?}\n{out}"
    );
    // Deleting the moved section leaves its predecessor on clean line
    // boundaries (the blank line that preceded the deleted heading
    // stays behind — the doc write path normalizes the trailing). The
    // moved `## Data` now nests under `# B`.
    let out =
        section_delete(&out, &["B", "Data"], SpanOwnership::Managed).expect("delete succeeds");
    assert_eq!(
        out,
        "# A\n\nintro\n\n# B\n\n```rust\nfn main() {}\n```\n\n- one\n\n"
    );
}

#[test]
fn link_add_bare_url_never_written_bare() {
    // A link target is always written as `[label](uri)` — a bare URL never
    // lands in the output (MD034 is enabled in the default set).
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = link_add(
        body,
        &["Links"],
        "RFC",
        "https://rfc-editor.org/rfc/rfc9686",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(
        out,
        "# Links\n\n[RFC](https://rfc-editor.org/rfc/rfc9686)\n"
    );
    assert!(
        !out.contains("https://rfc-editor.org/rfc/rfc9686\n"),
        "the bare URL must never be written on its own line: {out}"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md034 = findings
        .iter()
        .filter(|finding| finding.rule == "MD034")
        .count();
    assert_eq!(
        md034, 0,
        "MD034 must not fire on tool output: {findings:?}\n{out}"
    );
}

// ---------------------------------------------------------------------------
// Canonical tail: element ops must never land at or after the
// `## History` / `## Comments` tail — the root section's range includes
// the tail (it is a child heading), so an unclamped op would append
// INTO the history list (breaking the tail and, for a loose history
// list, MD076) or after it. The ops clamp to the tail start like
// `section_add` and `details_add`.
// ---------------------------------------------------------------------------

/// The canonical doc shape: a root section whose range covers a child
/// `## History` tail (every nask doc carries one).
const HISTORY_TAIL_DOC: &str = "# Ops\n\ntext\n\n## History\n\n- 2026-08-14T00:00:00Z created\n";

#[test]
fn list_item_add_never_targets_the_history_tail() {
    // The last list of the root section IS the history list: an
    // unclamped op appends into it, breaking the tail and firing MD076
    // (the history list is loose — blank-separated entries).
    let out = list_item_add(
        HISTORY_TAIL_DOC,
        &["Ops"],
        "item",
        "-",
        SpanOwnership::Managed,
    )
    .expect("new list");
    assert_eq!(
        out, "# Ops\n\ntext\n\n- item\n\n## History\n\n- 2026-08-14T00:00:00Z created\n",
        "the new list lands before the tail, never inside it: {out}"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(md, 0, "list output must lint clean: {findings:?}\n{out}");
}

#[test]
fn code_block_add_lands_before_history_tail() {
    let out = code_block_add(
        HISTORY_TAIL_DOC,
        &["Ops"],
        "rust",
        "fn main() {}\n",
        SpanOwnership::Managed,
    )
    .expect("code block");
    assert_eq!(
        out,
        "# Ops\n\ntext\n\n```rust\nfn main() {}\n```\n\n## History\n\n- 2026-08-14T00:00:00Z created\n",
        "the block lands before the tail: {out}"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "code block output must lint clean: {findings:?}\n{out}"
    );
}

#[test]
fn callout_add_lands_before_history_tail() {
    let out = callout_add(
        HISTORY_TAIL_DOC,
        &["Ops"],
        "NOTE",
        "hi",
        SpanOwnership::Managed,
    )
    .expect("callout");
    assert_eq!(
        out, "# Ops\n\ntext\n\n> [!NOTE]\n> hi\n\n## History\n\n- 2026-08-14T00:00:00Z created\n",
        "the callout lands before the tail: {out}"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(md, 0, "callout output must lint clean: {findings:?}\n{out}");
}

#[test]
fn link_add_lands_before_history_tail() {
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = link_add(
        HISTORY_TAIL_DOC,
        &["Ops"],
        "RFC",
        "https://rfc-editor.org/rfc/rfc9686",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(
        out,
        "# Ops\n\ntext\n\n[RFC](https://rfc-editor.org/rfc/rfc9686)\n\n## History\n\n- 2026-08-14T00:00:00Z created\n",
        "the link lands before the tail: {out}"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(md, 0, "link output must lint clean: {findings:?}\n{out}");
}

#[test]
fn wikilink_add_lands_before_history_tail() {
    let targets = &LinkTargets::live(["docs/a.md"]);
    let out = wikilink_add(
        HISTORY_TAIL_DOC,
        &["Ops"],
        "docs/a.md",
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(
        out, "# Ops\n\ntext\n\n[[docs/a.md]]\n\n## History\n\n- 2026-08-14T00:00:00Z created\n",
        "the wikilink lands before the tail: {out}"
    );
    let findings = lint_markdown(&out, &MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "wikilink output must lint clean: {findings:?}\n{out}"
    );
}

#[test]
fn wikilink_add_plain_and_aliased() {
    let body = "# Links\n\nsee [[foo]] and [[bar|Bar]]\n";
    let resolvable = ["baz"];
    let plain = wikilink_add(
        body,
        &["Links"],
        "baz",
        None,
        "",
        &LinkTargets::live(resolvable),
        SpanOwnership::Managed,
    )
    .expect("plain link");
    assert_eq!(plain, "# Links\n\nsee [[foo]] and [[bar|Bar]]\n\n[[baz]]\n");
    let aliased = wikilink_add(
        body,
        &["Links"],
        "baz",
        Some("Baz"),
        "",
        &LinkTargets::live(resolvable),
        SpanOwnership::Managed,
    )
    .expect("aliased link");
    assert_eq!(
        aliased,
        "# Links\n\nsee [[foo]] and [[bar|Bar]]\n\n[[baz|Baz]]\n"
    );
}

#[test]
fn wikilink_add_invalid_targets_error() {
    let body = "# Links\n\n";
    for (target, alias) in [
        ("", None),
        ("a|b", None),
        ("a]]b", None),
        ("a", Some("b]]c")),
    ] {
        let err = wikilink_add(
            body,
            &["Links"],
            target,
            alias,
            "",
            &LinkTargets::live(["a"]),
            SpanOwnership::Managed,
        )
        .expect_err("invalid target");
        assert!(matches!(err, ParseError::EditFailed { .. }));
        assert!(err.to_string().contains("wikilink_add"));
    }
}

/// The wikilink target/alias grammar rejections are ONE site shared by
/// `wikilink_add`, `related_add_issue`, and `wikilink_edit`; the message
/// strings are pinned byte-for-byte at every entry point so the
/// consolidation cannot drift them.
#[test]
fn wikilink_grammar_rejections_are_byte_stable_across_entry_points() {
    let body = "# Links\n\n[[a]]\n";
    let targets = &LinkTargets::live(["a"]);
    let cases: &[(&str, Option<&str>, &str)] = &[
        ("", None, "target must not be empty"),
        (
            "a|b",
            None,
            "target must not contain `|` (use the alias argument)",
        ),
        ("a]]b", None, "target must not contain `]]`"),
        ("a", Some("b]]c"), "alias must not contain `]]`"),
    ];
    for (target, alias, expected) in cases {
        let err = wikilink_add(
            body,
            &["Links"],
            target,
            *alias,
            "",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("wikilink_add must reject");
        assert_eq!(
            err.to_string(),
            format!("wikilink_add: {expected}"),
            "wikilink_add {target:?}/{alias:?}"
        );

        let err = related_add_issue(body, target, *alias, "", targets, SpanOwnership::Managed)
            .expect_err("related_add_issue must reject");
        assert_eq!(
            err.to_string(),
            format!("related_add_issue: {expected}"),
            "related_add_issue {target:?}/{alias:?}"
        );

        let err = wikilink_edit(
            body,
            &["Links"],
            1,
            Some(*target),
            *alias,
            "",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("wikilink_edit must reject");
        assert_eq!(
            err.to_string(),
            format!("wikilink_edit: {expected}"),
            "wikilink_edit {target:?}/{alias:?}"
        );
    }
    // The alias-only edit path (target unchanged) validates the alias
    // through the same grammar site.
    let err = wikilink_edit(
        body,
        &["Links"],
        1,
        None,
        Some("b]]c"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("alias-only edit must reject");
    assert_eq!(
        err.to_string(),
        "wikilink_edit: alias must not contain `]]`"
    );
}

#[test]
fn element_ops_missing_section_errors() {
    let body = "# Ops\n\n";
    assert!(matches!(
        list_item_add(body, &["Nope"], "x", "-", SpanOwnership::Managed)
            .expect_err("missing section"),
        ParseError::SectionNotFound { .. }
    ));
    assert!(matches!(
        callout_add(body, &["Nope"], "NOTE", "x", SpanOwnership::Managed)
            .expect_err("missing section"),
        ParseError::SectionNotFound { .. }
    ));
    assert!(matches!(
        code_block_add(body, &["Nope"], "", "x", SpanOwnership::Managed)
            .expect_err("missing section"),
        ParseError::SectionNotFound { .. }
    ));
    assert!(matches!(
        wikilink_add(
            body,
            &["Nope"],
            "x",
            None,
            "",
            &LinkTargets::default(),
            SpanOwnership::Managed
        )
        .expect_err("missing section"),
        ParseError::SectionNotFound { .. }
    ));
}

// ---------------------------------------------------------------------------
// Link ops
// ---------------------------------------------------------------------------

/// Vault-relative paths that resolve (the graph-node set at the boundary).
const LINK_RESOLVABLE: &[&str] = &["docs/a.md", "docs/b.md", "issues/TASK-1.md"];

#[test]
fn link_add_appends_resolving_relative_target() {
    let body = "# Links\n\nintro\n";
    let out = link_add(
        body,
        &["Links"],
        "Doc A",
        "docs/a.md",
        "docs/links.md",
        &LinkTargets::live(LINK_RESOLVABLE),
        SpanOwnership::Managed,
    )
    .expect("add succeeds");
    assert_eq!(out, "# Links\n\nintro\n\n[Doc A](./a.md)\n");
}

#[test]
fn link_add_accepts_missing_md_extension_and_external_urls() {
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = link_add(
        body,
        &["Links"],
        "A",
        "docs/a",
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(out, "# Links\n\n[A](./a.md)\n");
    let out = link_add(
        body,
        &["Links"],
        "RFC",
        "https://rfc-editor.org/rfc/rfc9686",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(
        out,
        "# Links\n\n[RFC](https://rfc-editor.org/rfc/rfc9686)\n"
    );
    let out = link_add(
        body,
        &["Links"],
        "HTTP",
        "http://example.com/x",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(out, "# Links\n\n[HTTP](http://example.com/x)\n");
    // A fragment after the path still resolves and rides the emitted form.
    let out = link_add(
        body,
        &["Links"],
        "Sec",
        "docs/b.md#intro",
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("add");
    assert_eq!(out, "# Links\n\n[Sec](./b.md#intro)\n");
}

#[test]
fn link_add_rejects_unresolvable_self_links_and_bad_forms() {
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    // Unresolvable relative target names the target.
    let err = link_add(
        body,
        &["Links"],
        "X",
        "docs/nope.md",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("unresolvable");
    assert!(matches!(err, ParseError::EditFailed { .. }));
    assert!(err.to_string().contains("link_add"));
    assert!(err.to_string().contains("docs/nope.md"));
    // Self-link, exact or extension-less.
    for uri in ["docs/a.md", "docs/a"] {
        let err = link_add(
            body,
            &["Links"],
            "X",
            uri,
            "docs/a.md",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("self-link");
        assert!(err.to_string().contains("self"), "{uri}: {err}");
    }
    // Traversal, absolute, and unsupported schemes.
    for uri in [
        "../docs/a.md",
        "/abs/path.md",
        "docs/../a.md",
        "mailto:x@y.z",
        "ftp://x/y",
    ] {
        let err = link_add(
            body,
            &["Links"],
            "X",
            uri,
            "",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("bad uri");
        assert!(err.to_string().contains("link_add"), "{uri}: {err}");
    }
    // Structural form errors (empty label/uri, newlines, brackets,
    // whitespace or unbalanced parens in the uri).
    for (label, uri) in [
        ("", "docs/a.md"),
        ("a\nb", "docs/a.md"),
        ("a[b", "docs/a.md"),
        ("a]b", "docs/a.md"),
        ("x", ""),
        ("x", "docs/a b.md"),
        ("x", "docs/a]b.md"),
        ("x", "docs/a(b.md"),
        ("x", "docs/a)b.md"),
    ] {
        let err = link_add(
            body,
            &["Links"],
            label,
            uri,
            "",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("invalid form");
        assert!(
            err.to_string().contains("link_add"),
            "{label:?} {uri:?}: {err}"
        );
    }
}

#[test]
fn link_add_rejects_issue_path_form_with_convention_error() {
    // Issue refs must use the [[PREFIX-xxxx]] wikilink form: any
    // `issues/...` markdown-link target is rejected with the locked
    // convention message — verbatim, with the uri in a `({uri})` suffix
    // (identical to the RELISSUE lint), whether or not the path could
    // resolve (issue paths change on status move and compact to the
    // archive).
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    for uri in ["issues/TASK-1.md", "issues/TASK-1", "issues/open/TASK-1.md"] {
        let err = link_add(
            body,
            &["Links"],
            "X",
            uri,
            "",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("issue path");
        assert!(matches!(err, ParseError::EditFailed { .. }));
        let message = err.to_string();
        let locked = format!(
            "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
             compact to the archive ({uri})"
        );
        assert!(
            message.contains(&locked),
            "{uri}: message must carry the locked verbatim text: {message}"
        );
    }
}

#[test]
fn link_add_rejects_the_source_relative_issue_path_spelling() {
    // The convention check keys on the RESOLVED destination: the
    // source-relative spelling of an issue path names the same file as
    // the vault-root form, so it must be rejected with the same locked
    // message — issue paths change on status move and compact to the
    // archive, whatever the caller typed.
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    for uri in ["../issues/TASK-1.md", "./../issues/TASK-1.md"] {
        let err = link_add(
            body,
            &["Links"],
            "X",
            uri,
            "docs/links.md",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("a source-relative issue path is the always-broken path form");
        assert!(matches!(err, ParseError::EditFailed { .. }), "{uri}: {err}");
        let message = err.to_string();
        assert!(
            message.contains(&format!(
                "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
                 compact to the archive ({uri})"
            )),
            "{uri}: the locked verbatim message must carry the caller's uri: {message}"
        );
    }
}

#[test]
fn link_edit_rejects_the_source_relative_issue_path_spelling() {
    // The same shared uri validator backs `link_edit`: the same rejection
    // applies on the edit path.
    let body = "# Links\n\n[Old](docs/a.md)\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let err = link_edit(
        body,
        &["Links"],
        1,
        None,
        Some("../issues/TASK-1.md"),
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("a source-relative issue path must be rejected");
    assert!(
        err.to_string()
            .contains("issue refs must use [[PREFIX-xxxx]]"),
        "{err}"
    );
}

#[test]
fn related_add_rejects_the_source_relative_issue_path_spelling() {
    // The third writer on the same validator.
    let body = "# Doc\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let err = related_add(
        body,
        "Issue",
        "../issues/TASK-1.md",
        "docs/doc.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("a source-relative issue path must be rejected");
    assert!(
        err.to_string()
            .contains("issue refs must use [[PREFIX-xxxx]]"),
        "{err}"
    );
}

#[test]
fn relative_doc_destinations_still_resolve_and_emit_canonically() {
    // Over-correction guard: only destinations that RESOLVE into the
    // configured issues tree are rejected. A legitimate relative doc
    // destination keeps resolving, and the writer keeps emitting the
    // canonical relative form.
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = link_add(
        body,
        &["Links"],
        "B",
        "./b.md",
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("a sibling doc link must still resolve");
    assert_eq!(out, "# Links\n\n[B](./b.md)\n");
    let out = link_add(
        body,
        &["Links"],
        "A",
        "docs/a",
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("the extension-less vault-root form must still resolve");
    assert_eq!(out, "# Links\n\n[A](./a.md)\n");
    let out = link_add(
        body,
        &["Links"],
        "B",
        "../docs/b.md",
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("a `../` destination inside the docs tree must still resolve");
    assert_eq!(out, "# Links\n\n[B](./b.md)\n");
}

#[test]
fn relative_escapes_and_self_links_still_reject() {
    // The resolved-destination convention check must not accept escapes,
    // absolute destinations, or self-links.
    let body = "# Links\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    for uri in [
        "../../peer.md",
        "../../../peer.md",
        "docs/../../peer.md",
        "/etc/passwd.md",
        "..\\peer.md",
        "../peer.md",
    ] {
        let err = link_add(
            body,
            &["Links"],
            "X",
            uri,
            "docs/links.md",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("an escaping or absolute destination must stay rejected");
        assert!(err.to_string().contains("link_add"), "{uri}: {err}");
    }
    for uri in ["docs/a.md", "docs/a", "./a.md", "../docs/a.md"] {
        let err = link_add(
            body,
            &["Links"],
            "X",
            uri,
            "docs/a.md",
            targets,
            SpanOwnership::Managed,
        )
        .expect_err("a self-link must stay rejected");
        assert!(err.to_string().contains("self"), "{uri}: {err}");
    }
}

#[test]
fn link_list_reports_indexed_links_per_section() {
    let body = "# Links\n\n[a](docs/a.md) and [b](https://x.y)\n\n# Other\n\n[c](docs/b.md)\n";
    assert_eq!(
        link_list(body, &["Links"]).expect("list"),
        vec![
            LinkInfo {
                index: 1,
                label: "a".into(),
                uri: "docs/a.md".into(),
            },
            LinkInfo {
                index: 2,
                label: "b".into(),
                uri: "https://x.y".into(),
            },
        ]
    );
    assert_eq!(
        link_list(body, &["Other"]).expect("list"),
        vec![LinkInfo {
            index: 1,
            label: "c".into(),
            uri: "docs/b.md".into(),
        }]
    );
    assert!(matches!(
        link_list(body, &["Nope"]).expect_err("missing section"),
        ParseError::SectionNotFound { .. }
    ));
}

#[test]
fn link_list_reports_a_code_span_label_unmasked() {
    let body = "# Links\n\n[`docs/a.md`](docs/a.md) and [See `gh` docs](docs/b.md)\n";
    assert_eq!(
        link_list(body, &["Links"]).expect("list"),
        vec![
            LinkInfo {
                index: 1,
                label: "`docs/a.md`".into(),
                uri: "docs/a.md".into(),
            },
            LinkInfo {
                index: 2,
                label: "See `gh` docs".into(),
                uri: "docs/b.md".into(),
            },
        ]
    );
}

#[test]
fn link_edit_replaces_label_uri_or_both() {
    let body = "# Links\n\n[Old](docs/a.md)\n\n[Keep](https://example.com)\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = link_edit(
        body,
        &["Links"],
        1,
        Some("New"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("label edit");
    assert_eq!(
        out,
        "# Links\n\n[New](docs/a.md)\n\n[Keep](https://example.com)\n"
    );
    let out = link_edit(
        body,
        &["Links"],
        1,
        None,
        Some("docs/b.md"),
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("uri edit");
    assert_eq!(
        out,
        "# Links\n\n[Old](./b.md)\n\n[Keep](https://example.com)\n"
    );
    let out = link_edit(
        body,
        &["Links"],
        1,
        Some("Both"),
        Some("docs/b.md"),
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("both edit");
    assert_eq!(
        out,
        "# Links\n\n[Both](./b.md)\n\n[Keep](https://example.com)\n"
    );
    // Re-applying the same label is a byte-stable no-op.
    let noop = link_edit(
        body,
        &["Links"],
        1,
        Some("Old"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("no-op");
    assert_eq!(noop, body);
}

#[test]
fn link_edit_without_label_preserves_a_code_span_label() {
    // A uri-only edit never persists a label the caller did not ask to
    // change: the re-render reads the current label from the source.
    let body = "# Links\n\n[`docs/a.md`](docs/a.md) and [plain](docs/b.md)\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = link_edit(
        body,
        &["Links"],
        1,
        None,
        Some("docs/b.md"),
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("uri edit");
    assert_eq!(
        out,
        "# Links\n\n[`docs/a.md`](./b.md) and [plain](docs/b.md)\n"
    );
    // Already-canonical source: a same-uri edit stays byte-stable.
    let canonical = "# Links\n\n[`docs/a.md`](./a.md)\n";
    let noop = link_edit(
        canonical,
        &["Links"],
        1,
        None,
        Some("docs/a.md"),
        "docs/links.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("no-op");
    assert_eq!(noop, canonical);
}

#[test]
fn link_edit_errors_loudly() {
    let body = "# Links\n\n[Old](docs/a.md)\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let err = link_edit(
        body,
        &["Links"],
        2,
        Some("X"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("out of range");
    assert!(err.to_string().contains("link 2 not found"));
    let err = link_edit(
        body,
        &["Links"],
        1,
        None,
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("nothing to change");
    assert!(err.to_string().contains("nothing to change"));
    let err = link_edit(
        body,
        &["Links"],
        1,
        None,
        Some("docs/nope.md"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("changed uri must validate");
    assert!(err.to_string().contains("docs/nope.md"));
    // Editing a link onto an issue path is rejected with the convention
    // error, exactly like link_add — the locked verbatim message.
    let err = link_edit(
        body,
        &["Links"],
        1,
        None,
        Some("issues/TASK-1.md"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("issue path");
    assert!(
        err.to_string().contains(
            "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
             compact to the archive (issues/TASK-1.md)"
        ),
        "locked verbatim message: {err}"
    );
    let err = link_edit(
        body,
        &["Links"],
        1,
        Some("a\nb"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("changed label must validate");
    assert!(err.to_string().contains("link_edit"));
}

#[test]
fn link_remove_drops_blank_lines_and_keeps_inline_context() {
    let body = "# Links\n\n[Standalone](docs/a.md)\n\nsee [Inline](https://example.com) for more\n";
    // Removing the standalone link drops its whole line.
    let out = link_remove(body, &["Links"], 1, SpanOwnership::Managed).expect("remove line");
    assert_eq!(
        out,
        "# Links\n\nsee [Inline](https://example.com) for more\n"
    );
    // Removing the inline link keeps the line (now with a gap).
    let out = link_remove(&out, &["Links"], 1, SpanOwnership::Managed).expect("remove inline");
    assert_eq!(out, "# Links\n\nsee  for more\n");
    // Out-of-range errors loudly with the link count.
    let err = link_remove(body, &["Links"], 3, SpanOwnership::Managed).expect_err("out of range");
    assert!(err.to_string().contains("link 3 not found"));
    assert!(err.to_string().contains("2 links"));
}

#[test]
fn related_add_creates_related_section_at_end() {
    let body = "# Doc\n\nintro\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = related_add(
        body,
        "Doc A",
        "docs/a.md",
        "docs/doc.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("related add");
    assert_eq!(out, "# Doc\n\nintro\n\n## Related\n\n- [Doc A](./a.md)\n");
}

#[test]
fn related_add_rejects_issue_path_form_with_convention_error() {
    // Issue refs in ## Related must use the [[PREFIX-xxxx]] wikilink
    // form (via wikilink_add); the always-broken issues/ path form is
    // rejected with the locked convention message.
    let body = "# Doc\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let err = related_add(
        body,
        "Issue",
        "issues/TASK-1.md",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("issue path");
    let message = err.to_string();
    let locked = "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
                  compact to the archive (issues/TASK-1.md)";
    assert!(message.contains(locked), "{message}");
}

#[test]
fn related_add_creates_section_before_history() {
    // The canonical tail order is `## Related` → `## History` →
    // `## Comments`; creating the section must insert it BEFORE an
    // existing `## History` (a section after History would trip the
    // HISTORY lint rule).
    let body = "# Doc\n\nintro\n\n## History\n\n- 2026-08-08T00:00:00Z created\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = related_add(
        body,
        "Doc A",
        "docs/a.md",
        "docs/doc.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("related add");
    assert_eq!(
        out,
        "# Doc\n\nintro\n\n## Related\n\n- [Doc A](./a.md)\n\n## History\n\n- 2026-08-08T00:00:00Z created\n"
    );
}

#[test]
fn related_add_creates_section_before_comments_when_no_history() {
    // Without `## History`, the section lands before `## Comments`
    // (still the canonical tail order).
    let body = "# Doc\n\nintro\n\n## Comments\n\n```yaml\n- id: c1\n```\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let out = related_add(
        body,
        "Doc A",
        "docs/a.md",
        "docs/doc.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect("related add");
    assert_eq!(
        out,
        "# Doc\n\nintro\n\n## Related\n\n- [Doc A](./a.md)\n\n## Comments\n\n```yaml\n- id: c1\n```\n"
    );
}

#[test]
fn related_add_issue_writes_plain_and_aliased_wikilink_entries() {
    // Issue refs in `## Related` use the `[[PREFIX-xxxx]]` form: plain,
    // or with the alias written through the `[[target|alias]]` syntax.
    let body = "# Doc\n\nintro\n";
    let targets = LinkTargets {
        paths: vec!["issues/open/TASK-1.md".to_string()],
        doc_ids: Vec::new(),
        archived: vec!["NASK-closed".to_string()],
        trashed: vec!["NASK-dead".to_string()],
        issues_prefix: "issues".to_string(),
        trash_archive: "issues/.archive/trash.jsonl".to_string(),
    };
    let out = related_add_issue(
        body,
        "NASK-closed",
        None,
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("archived id");
    assert_eq!(out, "# Doc\n\nintro\n\n## Related\n\n- [[NASK-closed]]\n");
    let out = related_add_issue(
        body,
        "TASK-1",
        Some("Task one"),
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("live stem");
    assert_eq!(
        out,
        "# Doc\n\nintro\n\n## Related\n\n- [[TASK-1|Task one]]\n"
    );
}

#[test]
fn related_add_issue_creates_section_before_history() {
    let body = "# Doc\n\nintro\n\n## History\n\n- created\n";
    let targets = LinkTargets {
        paths: vec!["issues/open/TASK-1.md".to_string()],
        doc_ids: Vec::new(),
        archived: Vec::new(),
        trashed: Vec::new(),
        issues_prefix: "issues".to_string(),
        trash_archive: "issues/.archive/trash.jsonl".to_string(),
    };
    let out = related_add_issue(body, "TASK-1", None, "", &targets, SpanOwnership::Managed)
        .expect("related add issue");
    assert_eq!(
        out,
        "# Doc\n\nintro\n\n## Related\n\n- [[TASK-1]]\n\n## History\n\n- created\n"
    );
}

#[test]
fn related_add_issue_validates_targets_like_wikilink() {
    let body = "# Doc\n\n";
    let targets = LinkTargets {
        paths: vec!["issues/open/TASK-1.md".to_string()],
        doc_ids: Vec::new(),
        archived: Vec::new(),
        trashed: vec!["NASK-dead".to_string()],
        issues_prefix: "issues".to_string(),
        trash_archive: "issues/.archive/trash.jsonl".to_string(),
    };
    let err = related_add_issue(
        body,
        "NASK-dead",
        None,
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect_err("trashed");
    let message = err.to_string();
    assert!(message.contains("deleted issue"), "{message}");
    assert!(message.contains("trash.jsonl"), "{message}");
    let err = related_add_issue(body, "ghost", None, "", &targets, SpanOwnership::Managed)
        .expect_err("unresolvable");
    assert!(err.to_string().contains("does not resolve"), "{err}");
    let err = related_add_issue(
        body,
        "TASK-1",
        None,
        "issues/open/TASK-1.md",
        &targets,
        SpanOwnership::Managed,
    )
    .expect_err("self-link");
    assert!(err.to_string().contains("self-link"), "{err}");
}

#[test]
fn related_list_merges_links_and_wikilinks_in_source_order() {
    let body =
        "# Doc\n\n## Related\n\n- [Doc A](docs/a.md)\n- [[TASK-1]]\n- [[NASK-closed|Closed one]]\n";
    let entries = related_list(body);
    let rendered: Vec<(RelatedEntryKind, Option<String>, String)> = entries
        .iter()
        .map(|entry| (entry.kind, entry.label.clone(), entry.target.clone()))
        .collect();
    assert_eq!(rendered.len(), 3);
    assert_eq!(
        rendered[0],
        (
            RelatedEntryKind::Link,
            Some("Doc A".to_string()),
            "docs/a.md".to_string()
        )
    );
    assert_eq!(
        rendered[1],
        (RelatedEntryKind::Wikilink, None, "TASK-1".to_string())
    );
    assert_eq!(
        rendered[2],
        (
            RelatedEntryKind::Wikilink,
            Some("Closed one".to_string()),
            "NASK-closed".to_string()
        )
    );
    assert_eq!(
        entries.iter().map(|e| e.index).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        related_list("# Doc\n\nno section\n"),
        [] as [nask_core::edit_ops::RelatedEntry; 0]
    );
}

#[test]
fn related_list_reports_a_code_span_label_unmasked() {
    let body = "# Doc\n\n## Related\n\n- [`docs/a.md`](docs/a.md)\n- [See `gh` docs](https://example.com/gh)\n";
    let entries = related_list(body);
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[0].label.as_deref(), Some("`docs/a.md`"));
    assert_eq!(entries[0].target, "docs/a.md");
    assert_eq!(entries[1].label.as_deref(), Some("See `gh` docs"));
    assert_eq!(entries[1].target, "https://example.com/gh");
}

#[test]
fn related_remove_drops_a_trailing_annotation_with_its_item() {
    // The removal takes the whole list item (marker + link + annotation)
    // and leaves the neighboring entries intact: a span-only removal would
    // leave `-  — annotation` (MD030) for a trailing-annotated entry,
    // which the edit pipeline's lint gate would then reject.
    let body = "# Doc\n\n## Related\n\n- [[TASK-1]]\n\
                - [[NASK-aaaaaa]] — related\n\
                - [[TASK-2]]\n";
    let (out, removed) = related_remove(
        body,
        RelatedEntryKind::Wikilink,
        "NASK-aaaaaa",
        "docs/doc.md",
    )
    .expect("remove annotated");
    assert_eq!(removed, 1);
    assert_eq!(out, "# Doc\n\n## Related\n\n- [[TASK-1]]\n- [[TASK-2]]\n");

    // A markdown-link entry with a trailing annotation behaves the same.
    let body = "# Doc\n\n## Related\n\n\
                - [Spec](docs/spec.md) — the v2 spec\n\
                - [Other](docs/other.md)\n";
    let (out, removed) =
        related_remove(body, RelatedEntryKind::Link, "docs/spec.md", "docs/doc.md")
            .expect("remove annotated link");
    assert_eq!(removed, 1);
    assert_eq!(out, "# Doc\n\n## Related\n\n- [Other](docs/other.md)\n");
}

#[test]
fn related_remove_drops_a_multi_link_annotated_item_whole() {
    // A multi-link item line (`- [[A]] — supersedes [[B]]`) is removable
    // as a UNIT: removing any link on the line removes the whole item
    // (all links + annotation), so a span-only removal cannot leave
    // `-  — supersedes …` (MD030).
    let body = "# Doc\n\n## Related\n\n- [[TASK-1]]\n\
                - [[NASK-cccccc]] — supersedes [[NASK-dddddd]]\n\
                - [[TASK-2]]\n";
    let (out, removed) = related_remove(
        body,
        RelatedEntryKind::Wikilink,
        "NASK-cccccc",
        "docs/doc.md",
    )
    .expect("remove the first link of a multi-link item");
    assert_eq!(removed, 1);
    assert_eq!(out, "# Doc\n\n## Related\n\n- [[TASK-1]]\n- [[TASK-2]]\n");
    // The sibling link left with the item: removing it is a no-op.
    let (out2, removed2) = related_remove(
        &out,
        RelatedEntryKind::Wikilink,
        "NASK-dddddd",
        "docs/doc.md",
    )
    .expect("the gone sibling is a no-op");
    assert_eq!(removed2, 0);
    assert_eq!(out2, out);
}

#[test]
fn related_remove_dedupes_a_duplicate_target_on_one_item() {
    // An item line carrying the SAME target twice expands to one whole-item
    // span — count 1, not 2, and the second removal must not fire against
    // shifted offsets.
    let body = "# Doc\n\n## Related\n\n- [[TASK-0]]\n- [[DUP-1]] and [[DUP-1]]\n- [[TASK-2]]\n";
    let (out, removed) = related_remove(body, RelatedEntryKind::Wikilink, "DUP-1", "docs/doc.md")
        .expect("remove duplicated link");
    assert_eq!(removed, 1);
    assert_eq!(out, "# Doc\n\n## Related\n\n- [[TASK-0]]\n- [[TASK-2]]\n");
}

#[test]
fn related_remove_by_kind_and_target() {
    let body = "# Doc\n\n## Related\n\n- [Doc A](docs/a.md)\n- [[TASK-1]]\n- [[NASK-closed|Closed one]]\n- [Doc B](docs/b.md)\n";
    let (out, removed) = related_remove(
        body,
        RelatedEntryKind::Wikilink,
        "NASK-closed",
        "docs/doc.md",
    )
    .expect("remove wikilink");
    assert_eq!(removed, 1);
    assert_eq!(
        out,
        "# Doc\n\n## Related\n\n- [Doc A](docs/a.md)\n- [[TASK-1]]\n- [Doc B](docs/b.md)\n"
    );
    let (out, removed) = related_remove(&out, RelatedEntryKind::Link, "docs/b.md", "docs/doc.md")
        .expect("remove link");
    assert_eq!(removed, 1);
    assert_eq!(
        out,
        "# Doc\n\n## Related\n\n- [Doc A](docs/a.md)\n- [[TASK-1]]\n"
    );
    // Removing an absent target is a byte-stable no-op.
    let (out2, removed) =
        related_remove(&out, RelatedEntryKind::Link, "docs/nope.md", "docs/doc.md")
            .expect("no-op remove");
    assert_eq!(removed, 0);
    assert_eq!(out2, out);
    // Removing the last entry leaves a section without links (the caller
    // may then delete the section); the section itself stays.
    let (out3, removed) = related_remove(&out, RelatedEntryKind::Wikilink, "TASK-1", "docs/doc.md")
        .expect("remove last");
    assert_eq!(removed, 1);
    assert!(out3.contains("## Related"), "{out3}");
}

#[test]
fn related_add_appends_to_existing_related_list() {
    let body = "# Doc\n\nintro\n\n## Related\n\n- [A](docs/a.md)\n";
    let out = related_add(
        body,
        "B",
        "docs/b.md",
        "docs/doc.md",
        &LinkTargets::live(LINK_RESOLVABLE),
        SpanOwnership::Managed,
    )
    .expect("related add");
    assert_eq!(
        out,
        "# Doc\n\nintro\n\n## Related\n\n- [A](docs/a.md)\n- [B](./b.md)\n"
    );
}

#[test]
fn related_add_keeps_link_validation() {
    let body = "# Doc\n\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let err = related_add(
        body,
        "X",
        "docs/nope.md",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("unresolvable");
    assert!(err.to_string().contains("related_add"));
    let err = related_add(
        body,
        "X",
        "docs/a.md",
        "docs/a.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("self-link");
    assert!(err.to_string().contains("self"));
}

#[test]
fn wikilink_add_resolves_targets_and_rejects_self_links() {
    let body = "# Links\n\n";
    let resolvable = ["docs/a.md", "docs/b.md"];
    let targets = &LinkTargets::live(resolvable);
    let out = wikilink_add(
        body,
        &["Links"],
        "docs/a.md",
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("exact target");
    assert_eq!(out, "# Links\n\n[[docs/a.md]]\n");
    let out = wikilink_add(
        body,
        &["Links"],
        "b",
        Some("B"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("stem target");
    assert_eq!(out, "# Links\n\n[[b|B]]\n");
    let err = wikilink_add(
        body,
        &["Links"],
        "nope",
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("unresolvable");
    assert!(err.to_string().contains("wikilink_add"));
    assert!(err.to_string().contains("nope"));
    let err = wikilink_add(
        body,
        &["Links"],
        "a",
        None,
        "docs/a.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("self-link");
    assert!(err.to_string().contains("self"), "{err}");
    let err = wikilink_add(
        body,
        &["Links"],
        "docs/a.md",
        None,
        "docs/a.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("self-link exact");
    assert!(err.to_string().contains("self"), "{err}");
}

#[test]
fn wikilink_add_is_archive_aware() {
    // A closed-archived issue id resolves as [[PREFIX-xxxx]]; a trashed
    // id errors loudly naming the trash archive; an unknown id errors
    // with the generic unresolvable message.
    let body = "# Links\n\n";
    let targets = LinkTargets {
        paths: vec!["docs/a.md".to_string()],
        doc_ids: Vec::new(),
        archived: vec!["NASK-1234".to_string()],
        trashed: vec!["NASK-dead".to_string()],
        issues_prefix: "issues".to_string(),
        trash_archive: "issues/.archive/trash.jsonl".to_string(),
    };
    let out = wikilink_add(
        body,
        &["Links"],
        "NASK-1234",
        None,
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("archived id");
    assert_eq!(out, "# Links\n\n[[NASK-1234]]\n");
    let err = wikilink_add(
        body,
        &["Links"],
        "NASK-dead",
        None,
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect_err("trashed");
    let message = err.to_string();
    assert!(message.contains("deleted issue"), "{message}");
    assert!(message.contains("trash.jsonl"), "{message}");
    let err = wikilink_add(
        body,
        &["Links"],
        "NASK-ghost",
        None,
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect_err("unknown");
    assert!(err.to_string().contains("does not resolve"), "{}", err);
}

#[test]
fn wikilink_edit_updates_target_alias_and_clears_alias() {
    let body = "# Links\n\n[[a|A]]\n\n[[b]]\n";
    let resolvable = ["a", "b"];
    let targets = &LinkTargets::live(resolvable);
    let out = wikilink_edit(
        body,
        &["Links"],
        1,
        Some("b"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("target edit");
    assert_eq!(out, "# Links\n\n[[b|A]]\n\n[[b]]\n");
    let out = wikilink_edit(
        body,
        &["Links"],
        1,
        None,
        Some("Alpha"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("alias edit");
    assert_eq!(out, "# Links\n\n[[a|Alpha]]\n\n[[b]]\n");
    // An empty alias clears it.
    let out = wikilink_edit(
        body,
        &["Links"],
        1,
        None,
        Some(""),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("alias cleared");
    assert_eq!(out, "# Links\n\n[[a]]\n\n[[b]]\n");
    // Re-applying the same target is a byte-stable no-op.
    let noop = wikilink_edit(
        body,
        &["Links"],
        1,
        Some("a"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("no-op");
    assert_eq!(noop, body);
}

#[test]
fn wikilink_edit_errors_loudly() {
    let body = "# Links\n\n[[a]]\n";
    let err = wikilink_edit(
        body,
        &["Links"],
        2,
        Some("a"),
        None,
        "",
        &LinkTargets::live(["a"]),
        SpanOwnership::Managed,
    )
    .expect_err("out of range");
    assert!(err.to_string().contains("wikilink 2 not found"));
    let err = wikilink_edit(
        body,
        &["Links"],
        1,
        None,
        None,
        "",
        &LinkTargets::live(["a"]),
        SpanOwnership::Managed,
    )
    .expect_err("nothing to change");
    assert!(err.to_string().contains("nothing to change"));
    let err = wikilink_edit(
        body,
        &["Links"],
        1,
        Some("nope"),
        None,
        "",
        &LinkTargets::live(["a"]),
        SpanOwnership::Managed,
    )
    .expect_err("target must resolve");
    assert!(err.to_string().contains("nope"));
}

#[test]
fn wikilink_list_reports_indexed_links() {
    let body = "# Links\n\n[[a|A]] and [[b]]\n\n# Other\n\n[[c]]\n";
    assert_eq!(
        wikilink_list(body, &["Links"]).expect("list"),
        vec![
            WikilinkInfo {
                index: 1,
                target: "a".into(),
                alias: Some("A".into()),
            },
            WikilinkInfo {
                index: 2,
                target: "b".into(),
                alias: None,
            },
        ]
    );
    assert_eq!(
        wikilink_list(body, &["Other"]).expect("list"),
        vec![WikilinkInfo {
            index: 1,
            target: "c".into(),
            alias: None,
        }]
    );
}

#[test]
fn wikilink_list_reports_a_code_span_alias_unmasked() {
    let body = "# Links\n\n[[docs/a.md|`alias`]]\n";
    assert_eq!(
        wikilink_list(body, &["Links"]).expect("list"),
        vec![WikilinkInfo {
            index: 1,
            target: "docs/a.md".into(),
            alias: Some("`alias`".into()),
        }]
    );
}

#[test]
fn wikilink_edit_without_alias_preserves_a_code_span_alias() {
    // A target-only edit never persists an alias the caller did not ask
    // to change: the re-render reads the current alias from the source.
    let body = "# Links\n\n[[a|`alias`]] and [[b]]\n";
    let targets = &LinkTargets::live(["a", "b"]);
    let out = wikilink_edit(
        body,
        &["Links"],
        1,
        Some("b"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("target edit");
    assert_eq!(out, "# Links\n\n[[b|`alias`]] and [[b]]\n");
    // Already-canonical source: a same-target edit stays byte-stable.
    let noop = wikilink_edit(
        body,
        &["Links"],
        1,
        Some("a"),
        None,
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("no-op");
    assert_eq!(noop, body);
}

#[test]
fn wikilink_edit_alias_only_keeps_a_masked_target() {
    // The extractor reads target and alias bytes from the unmasked
    // source span, so a target may carry a masked `|` (or `]]`). An
    // alias-only edit must not re-validate or rebuild that unchanged
    // target: only the alias bytes in the source change.
    let body = "# Links\n\n[[`a|b`|old]] and [[`c]]d`]]\n";
    let targets = &LinkTargets::default();
    let out = wikilink_edit(
        body,
        &["Links"],
        1,
        None,
        Some("new"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("an alias-only edit must not re-validate the unchanged target");
    assert_eq!(out, "# Links\n\n[[`a|b`|new]] and [[`c]]d`]]\n");
    // Re-applying the same alias is a byte-stable no-op.
    let noop = wikilink_edit(
        &out,
        &["Links"],
        1,
        None,
        Some("new"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("the same-alias call is a no-op");
    assert_eq!(noop, out);
    // The masked-`]]` target takes an alias-only edit too.
    let out = wikilink_edit(
        body,
        &["Links"],
        2,
        None,
        Some("see"),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("a masked `]]` target must accept an alias-only edit");
    assert_eq!(out, "# Links\n\n[[`a|b`|old]] and [[`c]]d`|see]]\n");
    // Clearing the alias drops the alias bytes and nothing else.
    let cleared = wikilink_edit(
        body,
        &["Links"],
        1,
        None,
        Some(""),
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("the alias clears");
    assert_eq!(cleared, "# Links\n\n[[`a|b`]] and [[`c]]d`]]\n");
}

#[test]
fn wikilink_remove_drops_blank_lines_and_keeps_inline_context() {
    let body = "# Links\n\n[[a]]\n\nkeep [[b]] here\n";
    let out = wikilink_remove(body, &["Links"], 1, SpanOwnership::Managed).expect("remove line");
    assert_eq!(out, "# Links\n\nkeep [[b]] here\n");
    let out = wikilink_remove(&out, &["Links"], 1, SpanOwnership::Managed).expect("remove inline");
    assert_eq!(out, "# Links\n\nkeep  here\n");
    let err =
        wikilink_remove(body, &["Links"], 3, SpanOwnership::Managed).expect_err("out of range");
    assert!(err.to_string().contains("wikilink 3 not found"));
}

// ---------------------------------------------------------------------------
// GATE: a canonical doc created and edited through the tools must lint
// clean under MarkdownRules::default() — the set with MD031 (fence
// blanks), MD032 (list blanks), MD040 (fence languages), MD058 (table
// blanks) and MD070 (nested fence collision) enabled.
// ---------------------------------------------------------------------------

/// Assert that `text` carries zero `MD0xx` findings under `rules`.
fn assert_lint_clean(label: &str, text: &str, rules: &MarkdownRules) {
    let findings = lint_markdown(text, rules);
    let md0xx = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .collect::<Vec<_>>();
    assert!(
        md0xx.is_empty(),
        "{label} output must lint clean under the default rules: {md0xx:?}\n{text}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one sequential lint-clean gate over every op in dispatch order; splitting it would re-seed the document and lose the cross-op invariant"
)]
fn gate_tool_written_docs_lint_clean_under_default_rules() {
    // Create a canonical doc (frontmatter + body) and apply every edit op
    // in sequence — after EACH op the output lints clean under
    // MarkdownRules::default().
    let rules = MarkdownRules::default();
    let targets = LinkTargets::live(["docs/a.md"]);
    // The seed carries the canonical `## History` tail (every nask doc
    // has one): every op in the sequence must land before it — an op
    // that targeted the tail (or appended into the loose history list,
    // firing MD076) would fail here (the tail clamp).
    let mut out = "---\ntitle: Gate\ntype: doc\n---\n\n# Gate\n\nintro\n\n## History\n\n- 2026-08-14T00:00:00Z created\n\n- 2026-08-14T00:00:00Z updated\n"
        .to_string();
    assert_lint_clean("seed doc", &out, &rules);

    // Line edits on safe lines (inside a paragraph).
    out = line_insert(
        &out,
        Some("intro"),
        None,
        "more intro",
        InsertPosition::After,
    )
    .expect("line insert");
    assert_lint_clean("line_insert", &out, &rules);
    out = line_replace(&out, Some("more intro"), None, "intro again").expect("line replace");
    assert_lint_clean("line_replace", &out, &rules);
    out = line_remove(&out, Some("intro again"), None).expect("line remove");
    assert_lint_clean("line_remove", &out, &rules);

    // Section add with a table (the table create path).
    out = section_add(
        &out,
        &["Gate"],
        "## Data\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("section add");
    assert_lint_clean("section_add", &out, &rules);

    // Table ops.
    out = table_insert_row(&out, &["Gate", "Data"], &["b", "2"], SpanOwnership::Managed)
        .expect("insert row");
    assert_lint_clean("table_insert_row", &out, &rules);
    out = table_insert_column(
        &out,
        &["Gate", "Data"],
        "S",
        &["x", "y"],
        SpanOwnership::Managed,
    )
    .expect("insert column");
    assert_lint_clean("table_insert_column", &out, &rules);

    // Block elements appended to the section (at the document end).
    out = list_item_add(&out, &["Gate"], "item", "-", SpanOwnership::Managed).expect("list item");
    assert_lint_clean("list_item_add", &out, &rules);
    out = code_block_add(
        &out,
        &["Gate"],
        "rust",
        "fn main() {}\n",
        SpanOwnership::Managed,
    )
    .expect("code block");
    assert_lint_clean("code_block_add", &out, &rules);
    out = callout_add(&out, &["Gate"], "NOTE", "note", SpanOwnership::Managed).expect("callout");
    assert_lint_clean("callout_add", &out, &rules);
    out = link_add(
        &out,
        &["Gate"],
        "Doc A",
        "docs/a.md",
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("link add");
    assert_lint_clean("link_add", &out, &rules);
    out = wikilink_add(
        &out,
        &["Gate"],
        "docs/a.md",
        None,
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("wikilink add");
    assert_lint_clean("wikilink_add", &out, &rules);

    // A second top-level section: the block ops on the first section
    // now land directly before a heading — the blank-after boundary.
    // `position: end` is a SIBLING of the last real section (`## Data`
    // is level 2), so the new section normalizes to level 2.
    out = section_add(
        &out,
        &["Gate"],
        "## Extra\n\nmore\n",
        SectionPosition::End,
        SpanOwnership::Managed,
    )
    .expect("section add end");
    assert_lint_clean("section_add end", &out, &rules);
    out = list_item_add(&out, &["Gate"], "second", "-", SpanOwnership::Managed)
        .expect("list before heading");
    assert_lint_clean("list_item_add before heading", &out, &rules);
    out = code_block_add(
        &out,
        &["Gate"],
        "python",
        "print(1)\n",
        SpanOwnership::Managed,
    )
    .expect("code before heading");
    assert_lint_clean("code_block_add before heading", &out, &rules);

    // Section move: the moved section keeps blank lines around it. The
    // moved `## Data` lands after `## Extra` (both level-2 children of
    // Gate — with level-2 Extra there is no nesting under it).
    out = section_move(&out, &["Gate", "Data"], &["Extra"], SpanOwnership::Managed)
        .expect("section move");
    assert_lint_clean("section_move", &out, &rules);

    // Section delete: neighbors rejoin on clean boundaries. After the
    // move `## Data` follows `## Extra` but stays child of `# Gate`, so
    // it is deleted by its Gate-anchored path.
    out = section_delete(&out, &["Gate", "Data"], SpanOwnership::Managed).expect("section delete");
    assert_lint_clean("section_delete", &out, &rules);

    // Details ops (append, edit, insert-before).
    out = details_add(&out, None, "Why?", "Because.\n", SpanOwnership::Managed)
        .expect("details add")
        .text;
    assert_lint_clean("details_add", &out, &rules);
    out = details_edit(&out, 1, Some("Why indeed?"), None)
        .expect("details edit")
        .text;
    assert_lint_clean("details_edit", &out, &rules);
    out = details_add(&out, Some(1), "Before", "x\n", SpanOwnership::Managed)
        .expect("details add before")
        .text;
    assert_lint_clean("details_add before", &out, &rules);

    // Related section creation.
    out = related_add(
        &out,
        "Doc A",
        "docs/a.md",
        "",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("related add");
    assert_lint_clean("related_add", &out, &rules);
}

// ---------------------------------------------------------------------------
// Property tests: output re-parses, no-ops are byte-stable
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_section_read_reparses_or_loud(
        idx in 0..FIXTURES.len(),
        path in prop::collection::vec("[A-Za-z]{1,8}", 0..3),
    ) {
        let body = FIXTURES[idx];
        match section_read(body, &str_slice(&path), SpanOwnership::Managed) {
            Ok(_) => {}
            Err(error) => prop_assert!(is_loud(&error), "unexpected error: {error}"),
        }
    }

    #[test]
    fn prop_section_add_reparses_or_loud(
        idx in 0..FIXTURES.len(),
        path in prop::collection::vec("[A-Za-z]{1,8}", 0..3),
        content in "([A-Za-z]|\n| ){0,30}",
        position in prop::bool::ANY,
    ) {
        let body = FIXTURES[idx];
        let position = if position { SectionPosition::After } else { SectionPosition::End };
        let result = section_add(body, &str_slice(&path), &content, position, SpanOwnership::Managed);
        assert_loud_or_parses(body, result)?;
    }

    #[test]
    fn prop_section_move_reparses_or_loud_and_same_path_is_noop(
        idx in 0..FIXTURES.len(),
        from_path in prop::collection::vec("[A-Za-z]{1,8}", 0..3),
        to_path in prop::collection::vec("[A-Za-z]{1,8}", 0..3),
    ) {
        let body = FIXTURES[idx];
        let result = section_move(body, &str_slice(&from_path), &str_slice(&to_path), SpanOwnership::Managed);
        if from_path == to_path
            && let Ok(out) = &result
        {
            prop_assert_eq!(out, body, "moving a section after itself must be byte-stable");
        }
        assert_loud_or_parses(body, result)?;
    }

    #[test]
    fn prop_section_delete_reparses_or_loud(
        idx in 0..FIXTURES.len(),
        path in prop::collection::vec("[A-Za-z]{1,8}", 0..3),
    ) {
        let body = FIXTURES[idx];
        let result = section_delete(body, &str_slice(&path), SpanOwnership::Managed);
        assert_loud_or_parses(body, result)?;
    }

    #[test]
    fn prop_table_rows_loud_or_wellformed(
        idx in 0..FIXTURES.len(),
        section_path in prop::collection::vec("[A-Za-z]{1,8}", 1..2),
    ) {
        let body = FIXTURES[idx];
        match table_rows(body, &str_slice(&section_path), SpanOwnership::Managed) {
            Ok(rows) => {
                for row in &rows {
                    prop_assert!(row.iter().all(|cell| cell == cell.trim()),
                        "cells must be trimmed: {row:?}");
                }
            }
            Err(error) => prop_assert!(is_loud(&error), "unexpected error: {error}"),
        }
    }

    #[test]
    fn prop_table_insert_row_reparses_or_loud(
        idx in 0..FIXTURES.len(),
        section_path in prop::collection::vec("[A-Za-z]{1,8}", 1..2),
        row in prop::collection::vec("[A-Za-z ]{0,8}", 0..4),
    ) {
        let body = FIXTURES[idx];
        let result = table_insert_row(body, &str_slice(&section_path), &str_slice(&row), SpanOwnership::Managed);
        assert_loud_or_parses(body, result)?;
    }

    #[test]
    fn prop_table_insert_column_reparses_or_loud(
        idx in 0..FIXTURES.len(),
        section_path in prop::collection::vec("[A-Za-z]{1,8}", 1..2),
        header in "[A-Za-z ]{0,8}",
        values in prop::collection::vec("[A-Za-z ]{0,8}", 0..4),
    ) {
        let body = FIXTURES[idx];
        let result =
            table_insert_column(body, &str_slice(&section_path), &header, &str_slice(&values), SpanOwnership::Managed);
        assert_loud_or_parses(body, result)?;
    }

    #[test]
    fn prop_element_ops_reparse_or_loud(
        idx in 0..FIXTURES.len(),
        section_path in prop::collection::vec("[A-Za-z]{1,8}", 1..2),
        op in 0..4u32,
        (item, bullet) in ("[A-Za-z ]{0,12}", prop::sample::select(&["-", "*", "+", "1.", "5)", ""][..])),
        (kind, text) in ("[A-Za-z]{0,10}", "([A-Za-z]|\n| ){0,20}"),
        (language, code) in ("[A-Za-z]{0,8}", "([A-Za-z]|`|\n| ){0,20}"),
        (target, alias) in ("[A-Za-z]{0,12}", prop::option::of("[A-Za-z]{0,8}")),
    ) {
        let body = FIXTURES[idx];
        let path = str_slice(&section_path);
        let result = match op {
            0 => list_item_add(body, &path, &item, bullet, SpanOwnership::Managed),
            1 => callout_add(body, &path, &kind, &text, SpanOwnership::Managed),
            2 => code_block_add(body, &path, &language, &code, SpanOwnership::Managed),
            // The generated target is its own resolvable node, so the
            // success path (resolution) is exercised too.
            _ => wikilink_add(
                body,
                &path,
                &target,
                alias.as_deref(),
                "",
                &LinkTargets::live([target.as_str()]),
        SpanOwnership::Managed
            ),
        };
        assert_loud_or_parses(body, result)?;
    }
}

// ---------------------------------------------------------------------------
// Doc-ID resolution: wikilink and markdown link ops resolve a doc's
// frontmatter id; targeting the doc's own id is a self-link.
// ---------------------------------------------------------------------------

fn doc_id_targets() -> LinkTargets {
    LinkTargets {
        paths: vec!["docs/my-note.md".to_string(), "docs/other.md".to_string()],
        archived: Vec::new(),
        trashed: Vec::new(),
        doc_ids: vec![
            ("NASK-x1y2z3".to_string(), "docs/my-note.md".to_string()),
            ("NASK-y3z4w5".to_string(), "docs/other.md".to_string()),
        ],
        issues_prefix: "issues".to_string(),
        trash_archive: "issues/.archive/trash.jsonl".to_string(),
    }
}

#[test]
fn wikilink_add_resolves_doc_frontmatter_ids() {
    let body = "# Links\n\n";
    let out = wikilink_add(
        body,
        &["Links"],
        "NASK-x1y2z3",
        None,
        "docs/other.md",
        &doc_id_targets(),
        SpanOwnership::Managed,
    )
    .expect("doc id must resolve");
    assert_eq!(out, "# Links\n\n[[NASK-x1y2z3]]\n");
}

#[test]
fn wikilink_add_self_doc_id_is_a_self_link_error() {
    let body = "# Links\n\n";
    let err = wikilink_add(
        body,
        &["Links"],
        "NASK-x1y2z3",
        None,
        "docs/my-note.md",
        &doc_id_targets(),
        SpanOwnership::Managed,
    )
    .expect_err("the doc's own id is a self-link");
    let message = err.to_string();
    assert!(message.contains("self-link"), "{message}");
    assert!(
        !message.contains("does not resolve"),
        "a self-target must not be misreported as unresolvable: {message}"
    );
}

#[test]
fn link_add_resolves_doc_frontmatter_ids_and_rejects_self() {
    let targets = doc_id_targets();
    let body = "# Links\n\n";
    let out = link_add(
        body,
        &["Links"],
        "note",
        "NASK-x1y2z3",
        "docs/other.md",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("doc id must resolve for markdown links too");
    assert_eq!(out, "# Links\n\n[note](NASK-x1y2z3)\n");
    let err = link_add(
        body,
        &["Links"],
        "note",
        "NASK-y3z4w5",
        "docs/other.md",
        &targets,
        SpanOwnership::Managed,
    )
    .expect_err("the doc's own id is a self-link");
    assert!(err.to_string().contains("self-link"), "{err}");
}

#[test]
fn unresolvable_target_error_names_the_id_format() {
    let body = "# Links\n\n";
    let err = wikilink_add(
        body,
        &["Links"],
        "NASK-bogus1",
        None,
        "docs/my-note.md",
        &doc_id_targets(),
        SpanOwnership::Managed,
    )
    .expect_err("invalid id");
    let message = err.to_string();
    assert!(message.contains("NASK-bogus1"), "{message}");
    assert!(message.contains("PREFIX-"), "{message}");
}

#[test]
fn link_add_rejects_a_live_issue_id_as_a_markdown_destination() {
    // The id list spans every live node; an id that names an ISSUE is
    // not a markdown-link destination — issue refs are the
    // `[[PREFIX-xxxx]]` wikilink form. The write refuses loudly with
    // the convention message the issue-path checks carry, and the
    // wikilink form for the same id still resolves.
    let targets = LinkTargets {
        paths: vec![
            "docs/my-note.md".to_string(),
            "issues/open/NASK-5ndj2c-live-issue.md".to_string(),
        ],
        archived: Vec::new(),
        trashed: Vec::new(),
        doc_ids: vec![
            ("NASK-x1y2z3".to_string(), "docs/my-note.md".to_string()),
            (
                "NASK-5ndj2c".to_string(),
                "issues/open/NASK-5ndj2c-live-issue.md".to_string(),
            ),
        ],
        issues_prefix: "issues".to_string(),
        trash_archive: "issues/.archive/trash.jsonl".to_string(),
    };
    let body = "# Links\n\n";
    let err = link_add(
        body,
        &["Links"],
        "X",
        "NASK-5ndj2c",
        "docs/my-note.md",
        &targets,
        SpanOwnership::Managed,
    )
    .expect_err("a live issue id must not be a markdown-link destination");
    assert!(
        err.to_string()
            .contains("issue refs must use [[PREFIX-xxxx]]"),
        "the refusal must name the wikilink form: {err}"
    );
    let out = wikilink_add(
        body,
        &["Links"],
        "NASK-5ndj2c",
        None,
        "docs/my-note.md",
        &targets,
        SpanOwnership::Managed,
    )
    .expect("the issue id still resolves as a wikilink");
    assert_eq!(out, "# Links\n\n[[NASK-5ndj2c]]\n");
}

// ---------------------------------------------------------------------------
// Default (empty) section path + real addressable-section
// listings.
// ---------------------------------------------------------------------------

#[test]
fn section_read_empty_path_targets_the_doc_root() {
    let body = "# Title\n\n## Summary\n\nbody\n";
    let root =
        section_read(body, &[], SpanOwnership::Managed).expect("empty path reads the doc root");
    assert!(
        root.contains("# Title"),
        "root read must contain the body: {root}"
    );
    assert!(root.contains("## Summary"), "{root}");
}

#[test]
fn edit_ops_reject_empty_section_paths_with_an_actionable_error() {
    let body = "# Title\n\n## Related\n";
    let targets = &LinkTargets::live(["docs/a.md"]);
    let err = wikilink_add(
        body,
        &[],
        "docs/a.md",
        None,
        "docs/b.md",
        targets,
        SpanOwnership::Managed,
    )
    .expect_err("empty path must not be 'section not found: []'");
    let message = err.to_string();
    assert!(
        !message.contains("section not found: []"),
        "the unusable default error must be gone: {message}"
    );
    assert!(message.contains("section path is required"), "{message}");
}

#[test]
fn section_not_found_lists_real_addressable_headings_including_managed_tail() {
    // `doc`-type shape: Related/History/Comments are children of the H1
    // root — the hint must list them, not just the H1s.
    let body = "# Title\n\n## Summary\n\nbody\n\n## Related\n\n- [[x]]\n\n## History\n\n- created\n\n## Comments\n\n- c\n";
    let err = section_read(body, &["Nope"], SpanOwnership::Managed).expect_err("unknown section");
    let message = err.to_string();
    for expected in ["Summary", "Related", "History", "Comments"] {
        assert!(
            message.contains(expected),
            "the listing must include {expected}: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// The table finder finds GFM tables indented inside list
// items ("no table found" where a table exists is a silent lie).
// ---------------------------------------------------------------------------

const NESTED_TABLE_BODY: &str =
    "## Nested\n\n- a bullet item:\n\n  | col1 | col2 |\n  | --- | --- |\n  | x | y |\n";

#[test]
fn table_rows_finds_tables_nested_in_list_items() {
    let rows = table_rows(NESTED_TABLE_BODY, &["Nested"], SpanOwnership::Managed)
        .expect("nested table found");
    assert_eq!(rows, vec![vec!["col1", "col2"], vec!["x", "y"]]);
}

#[test]
fn table_insert_row_on_a_nested_table_rerenders_canonically() {
    let out = table_insert_row(
        NESTED_TABLE_BODY,
        &["Nested"],
        &["p", "q"],
        SpanOwnership::Managed,
    )
    .expect("nested edit");
    assert!(
        out.contains("| p | q |"),
        "the appended row is compact: {out}"
    );
    // The re-rendered table is readable through the same finder.
    let rows = table_rows(&out, &["Nested"], SpanOwnership::Managed).expect("still found");
    assert_eq!(
        rows.last().map(Vec::as_slice),
        Some(["p".to_string(), "q".to_string()].as_slice())
    );
}

/// The four section-scoped add ops require `path` at the schema level
/// (the runtime always rejects an empty path), while the genuinely
/// path-optional ops keep it optional.
#[test]
fn section_scoped_add_ops_require_path_in_the_schema() {
    let schema = serde_json::to_value(schemars::schema_for!(nask_core::element_ops::ElementOp))
        .expect("schema serializes");
    let variants = schema
        .get("oneOf")
        .and_then(serde_json::Value::as_array)
        .expect("ElementOp renders as a oneOf union");
    let required_for = |tag: &str| -> Vec<String> {
        let variant = variants
            .iter()
            .find(|variant| {
                variant
                    .get("properties")
                    .and_then(|properties| properties.get("op"))
                    .and_then(|op| op.get("const"))
                    .and_then(serde_json::Value::as_str)
                    == Some(tag)
            })
            .unwrap_or_else(|| panic!("the union carries {tag}"));
        variant
            .get("required")
            .and_then(serde_json::Value::as_array)
            .map_or_default(|required| {
                required
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
    };
    for tag in [
        "table_insert_row",
        "table_insert_column",
        "item_add",
        "callout_add",
    ] {
        assert!(
            required_for(tag).contains(&"path".to_string()),
            "{tag} must require `path` in the schema"
        );
    }
    for tag in ["section_add", "codeblock_add"] {
        assert!(
            !required_for(tag).contains(&"path".to_string()),
            "{tag} keeps `path` optional in the schema"
        );
    }
}

// ---------------------------------------------------------------------------
// Protection is the target's, not the kind's: a target that owns no managed
// section (a register entry, plain Markdown) has no `## Comments` span, no
// History/Comments tail and no tail-ordered `## Related`. The authored
// headings stay ordinary content the caller may write, delete and extend.
// ---------------------------------------------------------------------------

/// A registered file's authored managed-titled headings, in the shape a
/// repository front door carries.
const AUTHORED_TAIL_DOC: &str =
    "# Readme\n\ntext\n\n## History\n\nAuthored prose.\n\n## Comments\n\nAuthored comment prose.\n";

#[test]
fn span_ownership_follows_the_protection_context() {
    use nask_core::target::{ProtectionContext, RegisterMembership, TargetKind};

    for (context, expected) in [
        (
            ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Unregistered),
            SpanOwnership::Managed,
        ),
        (
            ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Registered),
            SpanOwnership::Unowned,
        ),
        (
            ProtectionContext::new(TargetKind::LiveIssue, RegisterMembership::Unregistered),
            SpanOwnership::Managed,
        ),
        (
            ProtectionContext::new(TargetKind::PlainMarkdown, RegisterMembership::Unregistered),
            SpanOwnership::Unowned,
        ),
    ] {
        assert_eq!(SpanOwnership::for_context(context), expected, "{context:?}");
    }
}

#[test]
fn the_span_door_skips_a_target_that_owns_no_managed_section() {
    let body = AUTHORED_TAIL_DOC;
    let added = section_add(
        body,
        &["Comments"],
        "### Note\n\nprose\n",
        SectionPosition::After,
        SpanOwnership::Unowned,
    )
    .expect("an authored Comments heading is ordinary content");
    assert!(added.contains("### Note"), "{added}");
    assert!(
        matches!(
            section_add(
                body,
                &["Comments"],
                "### Note\n",
                SectionPosition::After,
                SpanOwnership::Managed
            ),
            Err(ParseError::EditFailed { .. })
        ),
        "the docs-tree span door stays armed"
    );
}

#[test]
fn the_tail_clamp_skips_a_target_that_owns_no_managed_section() {
    let body = AUTHORED_TAIL_DOC;
    let unowned = list_item_add(body, &["Readme"], "later item", "-", SpanOwnership::Unowned)
        .expect("an authored History list is ordinary content");
    assert!(
        unowned.ends_with("- later item\n"),
        "the item appends into the authored list at the document end: {unowned}"
    );
    let managed = list_item_add(body, &["Readme"], "later item", "-", SpanOwnership::Managed)
        .expect("clamped append");
    assert!(
        !managed.ends_with("- later item\n"),
        "the docs-tree tail clamp keeps the item before `## History`: {managed}"
    );
    assert!(
        managed.contains("## History\n\nAuthored prose."),
        "the tail stays last on the docs-tree context: {managed}"
    );
}

#[test]
fn the_tail_guards_skip_a_target_that_owns_no_managed_section() {
    let body = AUTHORED_TAIL_DOC;
    let deleted = section_delete(body, &["History"], SpanOwnership::Unowned)
        .expect("an authored History section is ordinary content");
    assert!(!deleted.contains("## History"), "{deleted}");
    assert!(
        matches!(
            section_delete(body, &["History"], SpanOwnership::Managed),
            Err(ParseError::EditFailed { .. })
        ),
        "the docs-tree tail guard stays armed"
    );

    let moved = section_move(body, &["Comments"], &["Readme"], SpanOwnership::Unowned)
        .expect("an authored Comments section is ordinary content");
    assert!(moved.contains("## Comments"), "{moved}");
}

#[test]
fn related_add_treats_an_authored_history_as_content_for_an_unowned_span() {
    let body = "# Readme\n\ntext\n\n## History\n\nAuthored prose.\n";
    let targets = &LinkTargets::live(LINK_RESOLVABLE);
    let unowned = related_add(
        body,
        "Site",
        "https://example.com",
        "",
        targets,
        SpanOwnership::Unowned,
    )
    .expect("the fresh Related section lands at the document end");
    let history = unowned.find("## History").expect("History");
    let related = unowned.find("## Related").expect("Related");
    assert!(
        history < related,
        "an authored History heading is not the tail: {unowned}"
    );

    let managed = related_add(
        body,
        "Site",
        "https://example.com",
        "",
        targets,
        SpanOwnership::Managed,
    )
    .expect("the fresh Related section lands before the tail");
    let history = managed.find("## History").expect("History");
    let related = managed.find("## Related").expect("Related");
    assert!(
        related < history,
        "the docs-tree context keeps the canonical tail order: {managed}"
    );
}

#[test]
fn templated_declaration_is_not_an_address_but_concrete_heading_is() {
    let body = "# Acme\n\n## What Acme is\n\nx\n";
    let out = section_add(
        body,
        &["What Acme is"],
        "### Details\nd\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect("the concrete heading addresses the section");
    assert!(out.contains("### Details"), "{out}");

    let err = section_add(
        body,
        &["What {{ title }} is"],
        "### Details\nd\n",
        SectionPosition::After,
        SpanOwnership::Managed,
    )
    .expect_err("the declaration is not an address");
    assert!(matches!(err, ParseError::SectionNotFound { .. }));
    let message = err.to_string();
    assert!(
        message.contains("addressable sections: Acme, What Acme is"),
        "the error enumerates the concrete headings: {message}"
    );
}
