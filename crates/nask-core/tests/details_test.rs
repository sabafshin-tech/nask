// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Details-block extraction and edit-op tests: `<details>` /
//! `<summary>` / `</details>` collapsible sections (GFM-compatible HTML,
//! collapsed by default in GitHub/GitLab/Obsidian renderers).
//!
//! Contract under test:
//! - `details_blocks` lists top-level details blocks in document order
//!   with 1-based indices, summary text, content bytes, document line
//!   numbers, byte offsets, and a `closed` flag for unterminated blocks.
//!   Fenced code blocks are skipped for tag detection (a `<details>` in
//!   a fenced `html` sample block is not a block). Nested details are
//!   content of their outer block.
//! - `details_add` appends (default) or inserts before block N; the
//!   canonical render carries a blank line after `</summary>` (required
//!   for GitHub markdown rendering). An empty summary is rejected;
//!   content that would close the outer block is rejected with the
//!   content line number.
//! - `details_edit` replaces only the target block's summary and/or
//!   content — everything else is byte-identical; no-op edits return
//!   the input unchanged.
//! - `details_remove` removes the block including its trailing blank
//!   line and never merges the neighboring content.
//! - Errors are loud: index out of range (with count), multi-line
//!   summary, content closing the block.
//! - Every op output re-parses with `Document::parse`.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::details::{DetailsError, details_add, details_blocks, details_edit, details_remove};
use nask_core::edit_ops::SpanOwnership;
use nask_core::parse::Document;

/// Two details blocks with a trailing paragraph:
/// block 1 = lines 3-7 (summary "What is X?", content with a blank
/// separator line), block 2 = lines 9-13, no summary.
const DOC: &str = "# Notes\n\n<details>\n<summary>What is X?</summary>\n\nThe answer.\n</details>\n\n<details>\nNo summary here.\n</details>\ntail\n";

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

#[test]
fn details_blocks_list_blocks_with_full_metadata() {
    let scan = details_blocks(DOC);
    assert_eq!(scan.blocks.len(), 2);
    assert_eq!(scan.stray_closes, [] as [usize; 0]);

    let first = &scan.blocks[0];
    assert_eq!(first.index, 1);
    assert_eq!(first.summary, "What is X?");
    assert!(first.has_summary && first.summary_closed);
    assert_eq!(first.content, "\nThe answer.\n");
    assert_eq!(first.start_line, 3);
    assert_eq!(first.end_line, 7);
    assert!(first.closed);

    let second = &scan.blocks[1];
    assert_eq!(second.index, 2);
    assert_eq!(second.summary, "");
    assert!(!second.has_summary);
    assert_eq!(second.content, "No summary here.\n");
    assert!(second.closed);
}

#[test]
fn details_blocks_skip_fenced_code_and_inline_tags() {
    // `<details>` inside a fenced html block is sample code, not a
    // details block; `<details>` in a paragraph is not a block either.
    let doc = "```html\n<details>\n<summary>x</summary>\n</details>\n```\n\nText <details> not a block.\n";
    let scan = details_blocks(doc);
    assert!(
        scan.blocks.is_empty(),
        "no details blocks from fenced/paragraph tags: {:?}",
        scan.blocks
    );
}

#[test]
fn details_blocks_handle_nested_details_as_content() {
    let doc = "<details>\n<summary>Outer</summary>\n\n<details>\n<summary>Inner</summary>\n\ninner body\n</details>\n</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(
        scan.blocks.len(),
        1,
        "nested details are not separate blocks"
    );
    assert_eq!(scan.blocks[0].summary, "Outer");
    assert!(
        scan.blocks[0].content.contains("<details>"),
        "nested block is content of the outer block"
    );
    assert!(scan.blocks[0].closed);
}

#[test]
fn details_blocks_report_unterminated_blocks_as_open() {
    let doc = "intro\n\n<details>\n<summary>Never closed</summary>\n\nbody\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1);
    assert!(!scan.blocks[0].closed);
    assert_eq!(
        scan.blocks[0].end_line, 6,
        "runs to the end of the document"
    );
    assert_eq!(scan.blocks[0].end, doc.len());
}

#[test]
fn details_blocks_report_stray_closing_tags() {
    let doc = "before\n</details>\n\n<details>\n</details>\n</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.stray_closes, vec![2, 6], "one per orphan </details>");
}

#[test]
fn details_blocks_report_unclosed_summaries() {
    let doc = "<details>\n<summary>Unclosed\n\nbody\n</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1);
    assert!(scan.blocks[0].has_summary);
    assert!(!scan.blocks[0].summary_closed);
    assert!(scan.blocks[0].summary.contains("Unclosed"));
}

// ---------------------------------------------------------------------------
// Add
// ---------------------------------------------------------------------------

#[test]
fn details_add_appends_a_canonical_block() {
    let out = details_add(DOC, None, "Why?", "Because.\n", SpanOwnership::Managed)
        .expect("add")
        .text;
    Document::parse(&out).expect("output re-parses");
    assert!(
        out.ends_with("<details>\n<summary>Why?</summary>\n\nBecause.\n</details>\n"),
        "{out}"
    );
    // Everything before the appended block is byte-identical.
    assert!(out.starts_with(DOC));
}

#[test]
fn details_add_appends_before_history_keeping_history_last() {
    // A doc with a canonical `## History` tail — the appended block must
    // land BEFORE the History section (History-last invariant), so later
    // history entries never split the section.
    let doc = "# Notes\n\n## Details\n\ntext\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    let out = details_add(doc, None, "Why?", "Because.\n", SpanOwnership::Managed)
        .expect("add")
        .text;
    Document::parse(&out).expect("output re-parses");
    let details_at = out.find("<details>").expect("block present");
    let history_at = out.find("## History").expect("history present");
    assert!(
        details_at < history_at,
        "details block must precede ## History: {out}"
    );
    // Blank line between the block and the History heading (MD022).
    assert!(
        out.contains("</details>\n\n## History"),
        "blank line before ## History required: {out}"
    );
    // History entries stay contiguous at the end.
    assert!(
        out.ends_with("- 2026-08-01T00:00:00Z created\n"),
        "history entry must stay last: {out}"
    );
}

#[test]
fn details_add_inserts_before_block_n() {
    let out = details_add(DOC, Some(2), "Inserted", "Body\n", SpanOwnership::Managed)
        .expect("add")
        .text;
    Document::parse(&out).expect("output re-parses");
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks.len(), 3);
    assert_eq!(scan.blocks[0].summary, "What is X?");
    assert_eq!(scan.blocks[1].summary, "Inserted");
    assert_eq!(scan.blocks[2].summary, "", "the original no-summary block");
}

#[test]
fn details_add_inserts_before_block_with_blank_separation() {
    // A details block inserted before another block keeps a blank line
    // between them (the block's "surrounded by blank lines" shape) — it
    // never merges into the next block. The whole doc
    // lints clean under the default rules (MD033 is disabled, so the
    // raw HTML blocks themselves are inert).
    let out = details_add(DOC, Some(2), "Inserted", "Body\n", SpanOwnership::Managed)
        .expect("add")
        .text;
    assert!(
        out.contains("</details>\n\n<details>\n<summary>Inserted</summary>\n\nBody\n</details>\n\n<details>\nNo summary here.\n"),
        "the inserted block keeps a blank line on both sides: {out}"
    );
    let findings = nask_core::lint::lint_markdown(&out, &nask_core::lint::MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "details_add output must lint clean: {findings:?}\n{out}"
    );
}

#[test]
fn details_add_rejects_empty_and_multiline_summaries() {
    let err =
        details_add(DOC, None, "", "Body\n", SpanOwnership::Managed).expect_err("empty summary");
    assert!(
        matches!(err, DetailsError::EmptySummary),
        "empty summary: {err:?}"
    );
    let err = details_add(DOC, None, "two\nlines", "Body\n", SpanOwnership::Managed)
        .expect_err("multiline summary");
    assert!(
        matches!(err, DetailsError::SummaryMultiline),
        "multiline summary: {err:?}"
    );
}

#[test]
fn details_add_rejects_content_that_would_close_the_block() {
    let err = details_add(DOC, None, "S", "a\n</details>\nb\n", SpanOwnership::Managed)
        .expect_err("closing tag");
    assert!(
        matches!(err, DetailsError::ClosingTagInContent { line: 2 }),
        "names the content line: {err:?}"
    );
    // Balanced nested details in content is allowed.
    let ok = details_add(
        DOC,
        None,
        "S",
        "<details>\n<summary>Inner</summary>\n\ninner\n</details>\n",
        SpanOwnership::Managed,
    )
    .expect("balanced nesting allowed");
    Document::parse(&ok.text).expect("output re-parses");
}

#[test]
fn details_add_out_of_range_index_is_loud() {
    let err = details_add(DOC, Some(9), "S", "B\n", SpanOwnership::Managed).expect_err("bad index");
    assert!(
        matches!(err, DetailsError::IndexOutOfRange { index: 9, count: 2 }),
        "{err:?}"
    );
}

// ---------------------------------------------------------------------------
// Edit
// ---------------------------------------------------------------------------

#[test]
fn details_edit_replaces_summary_only_and_preserves_rest() {
    let out = details_edit(DOC, 1, Some("Renamed?"), None)
        .expect("edit")
        .text;
    Document::parse(&out).expect("output re-parses");
    assert!(out.contains("<summary>Renamed?</summary>"), "{out}");
    assert!(out.contains("The answer."), "content untouched");
    assert!(out.contains("No summary here."), "other blocks untouched");
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks[0].summary, "Renamed?");
    assert_eq!(
        scan.blocks[0].content, "\nThe answer.\n",
        "content byte-identical"
    );
}

#[test]
fn details_edit_replaces_content_only_and_preserves_rest() {
    let out = details_edit(DOC, 1, None, Some("New body\n"))
        .expect("edit")
        .text;
    Document::parse(&out).expect("output re-parses");
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks[0].summary, "What is X?", "summary untouched");
    assert!(
        scan.blocks[0].content.contains("New body"),
        "{:?}",
        scan.blocks[0].content
    );
    assert!(!scan.blocks[0].content.contains("The answer."));
    assert!(out.contains("No summary here."), "other blocks untouched");
}

#[test]
fn details_edit_adds_summary_to_summaryless_block() {
    let out = details_edit(DOC, 2, Some("New summary"), None)
        .expect("edit")
        .text;
    Document::parse(&out).expect("output re-parses");
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks[1].summary, "New summary");
    assert_eq!(
        scan.blocks[1].content, "No summary here.\n",
        "content untouched"
    );
}

#[test]
fn details_edit_removes_summary_with_empty_string() {
    let out = details_edit(DOC, 1, Some(""), None).expect("edit").text;
    Document::parse(&out).expect("output re-parses");
    let scan = details_blocks(&out);
    assert!(!scan.blocks[0].has_summary);
    assert!(scan.blocks[0].content.contains("The answer."));
}

#[test]
fn details_edit_noop_returns_input_byte_identical() {
    // The no-op is over *logical* content: the region's leading blank
    // line is the summary separator, not content, so it is not part of
    // what the caller passes (passing the raw region form would count
    // as "content with a leading blank line").
    let out = details_edit(DOC, 1, Some("What is X?"), Some("The answer."))
        .expect("edit")
        .text;
    assert_eq!(out, DOC, "identical summary+content is a no-op");
    let out = details_edit(DOC, 2, None, None).expect("edit").text;
    assert_eq!(out, DOC, "no changes is a no-op");
}

#[test]
fn details_edit_noop_holds_for_logical_content_form() {
    // Re-passing the block's logical content — without the region's
    // leading separator — must be a byte-identical no-op.
    for logical in ["The answer.", "The answer.\n"] {
        let change = details_edit(DOC, 1, None, Some(logical)).expect("edit");
        assert!(!change.changed, "no-op for {logical:?}");
        assert_eq!(change.text, DOC, "byte-identical for {logical:?}");
    }
}

#[test]
fn details_edit_content_preserves_blank_separator_after_summary() {
    // The blank line after `</summary>` is the separator GitHub needs
    // for markdown rendering inside the block; a content edit must
    // keep it (a splice that replaced the whole region would delete the
    // separator).
    let out = details_edit(DOC, 1, None, Some("New body."))
        .expect("edit")
        .text;
    Document::parse(&out).expect("output re-parses");
    assert!(
        out.contains("<summary>What is X?</summary>\n\nNew body.\n</details>"),
        "blank separator must survive the edit:\n{out}"
    );
    let scan = details_blocks(&out);
    assert_eq!(
        scan.blocks[0].content, "\nNew body.\n",
        "content region keeps its leading separator"
    );
}

#[test]
fn details_edit_summaryless_content_gets_no_separator() {
    // Blocks without a summary have no separator line: a content edit
    // must not invent one.
    let out = details_edit(DOC, 2, None, Some("Fresh."))
        .expect("edit")
        .text;
    Document::parse(&out).expect("output re-parses");
    assert!(out.contains("<details>\nFresh.\n</details>"), "{out}");
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks[1].content, "Fresh.\n");
}

#[test]
fn details_edit_empty_content_drops_separator_like_add() {
    // An empty content renders without the separator (matching
    // `details_add`'s empty-content convention).
    let out = details_edit(DOC, 1, None, Some("")).expect("edit").text;
    Document::parse(&out).expect("output re-parses");
    assert!(
        out.contains("<summary>What is X?</summary>\n</details>"),
        "empty content renders without the separator:\n{out}"
    );
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks[0].content, "");
}

#[test]
fn details_edit_out_of_range_and_multiline_summary_are_loud() {
    let err = details_edit(DOC, 9, None, None).expect_err("bad index");
    assert!(
        matches!(err, DetailsError::IndexOutOfRange { index: 9, count: 2 }),
        "{err:?}"
    );
    let err = details_edit(DOC, 1, Some("two\nlines"), None).expect_err("multiline");
    assert!(matches!(err, DetailsError::SummaryMultiline), "{err:?}");
}

#[test]
fn details_edit_rejects_content_closing_the_block() {
    let err = details_edit(DOC, 1, None, Some("x\n</details>\n")).expect_err("closing");
    assert!(
        matches!(err, DetailsError::ClosingTagInContent { line: 2 }),
        "{err:?}"
    );
}

// ---------------------------------------------------------------------------
// One-line summary form (`<details><summary>…</summary>` — the shape in
// GitHub's own docs): the summary lives on the opening line, so it
// counts as the block's first `<summary>` at depth 1.
// ---------------------------------------------------------------------------

#[test]
fn details_blocks_recognize_one_line_summary_form() {
    let doc = "<details><summary>Click to expand</summary>\n\nSome text\n</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1, "{scan:?}");
    let block = &scan.blocks[0];
    assert!(block.has_summary, "{block:?}");
    assert!(block.summary_closed, "{block:?}");
    assert_eq!(block.summary, "Click to expand");
    assert_eq!(block.summary_line, 1);
    assert_eq!(block.content, "\nSome text\n");
    assert!(block.closed);
    assert_eq!(block.start_line, 1);
    assert_eq!(block.end_line, 4);
}

#[test]
fn details_blocks_recognize_same_line_close_form() {
    let doc = "<details><summary>Click to expand</summary>body</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1, "{scan:?}");
    let block = &scan.blocks[0];
    assert!(block.closed, "{block:?}");
    assert_eq!(block.summary, "Click to expand");
    assert_eq!(block.content, "body");
    assert_eq!(block.content_start, doc.find("body").unwrap());
    assert_eq!(block.content_end, doc.find("</details>").unwrap());
    assert_eq!(block.end, doc.len());
}

#[test]
fn details_blocks_recognize_same_line_close_without_summary() {
    let doc = "<details>body</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1, "{scan:?}");
    let block = &scan.blocks[0];
    assert!(block.closed, "{block:?}");
    assert!(!block.has_summary, "{block:?}");
    assert_eq!(block.content, "body");
    assert_eq!(block.content_start, doc.find("body").unwrap());
    assert_eq!(block.content_end, doc.find("</details>").unwrap());
    assert_eq!(block.end, doc.len());
}

#[test]
fn details_blocks_report_unclosed_summary_in_one_line_form() {
    // `<details><summary>` with the closer on a later line is still a
    // summary (it opens on the opening line); an unclosed one swallows
    // the block and is reported as such.
    let doc = "<details><summary>Click to expand\n\nSome text\n</details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1);
    assert!(scan.blocks[0].has_summary);
    assert!(!scan.blocks[0].summary_closed);
    assert_eq!(scan.blocks[0].summary, "Click to expand\n\nSome text");

    // The trailing form — `</summary>` on the `</details>` line — is
    // closed: the summary text runs to the closing tag.
    let doc = "<details>\n<summary>Click to expand\nSome text</summary></details>\n";
    let scan = details_blocks(doc);
    assert_eq!(scan.blocks.len(), 1, "{scan:?}");
    assert!(scan.blocks[0].has_summary, "{scan:?}");
    assert!(scan.blocks[0].summary_closed, "{scan:?}");
    assert_eq!(scan.blocks[0].summary, "Click to expand\nSome text");
}

#[test]
fn details_edit_one_line_form_replaces_summary_not_duplicates() {
    let doc = "<details><summary>Click to expand</summary>\n\nSome text\n</details>\n";
    let out = details_edit(doc, 1, Some("Renamed"), None)
        .expect("edit")
        .text;
    Document::parse(&out).expect("output re-parses");
    assert_eq!(out.matches("<summary>").count(), 1, "{out}");
    assert!(
        out.contains("<details><summary>Renamed</summary>"),
        "replaces in place, no second summary line: {out}"
    );
    assert!(out.contains("Some text"), "content untouched: {out}");
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks[0].summary, "Renamed");
}

// ---------------------------------------------------------------------------
// Remove
// ---------------------------------------------------------------------------

#[test]
fn details_remove_drops_block_and_trailing_blank_line() {
    let doc = "head\n\n<details>\n<summary>S</summary>\n\nbody\n</details>\n\n<details>\n<summary>T</summary>\n</details>\n";
    let out = details_remove(doc, 1).expect("remove").text;
    Document::parse(&out).expect("output re-parses");
    assert!(!out.contains("summary>S</summary>"), "{out}");
    assert!(out.contains("<summary>T</summary>"), "block 2 survives");
    assert!(
        out.contains("head\n\n<details>"),
        "neighbors never merge: {out:?}"
    );
    let scan = details_blocks(&out);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.blocks[0].summary, "T");
}

#[test]
fn details_remove_out_of_range_is_loud() {
    let err = details_remove(DOC, 5).expect_err("bad index");
    assert!(
        matches!(err, DetailsError::IndexOutOfRange { index: 5, count: 2 }),
        "{err:?}"
    );
}
