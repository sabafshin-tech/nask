// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Fenced code-block extraction and edit-op tests.
//!
//! Contract under test:
//! - `codeblocks` lists fenced blocks (backtick and tilde runs) in
//!   document order with 1-based indices, first-token language, raw
//!   content bytes (blockquote `> ` container markers stripped),
//!   document line numbers, byte offsets, and a `closed`
//!   flag for unterminated fences. Indented code blocks are not listed.
//! - `codeblock_add` appends (default) or inserts before block N; the
//!   block is always placed on its own line; language defaults to `text`
//!   or a best-effort suggestion from the content.
//! - `codeblock_edit` replaces only the target block's language and/or
//!   content — everything else is byte-identical; no-op edits return the
//!   input unchanged.
//! - `codeblock_remove` removes the block including its trailing blank
//!   line and never merges the neighboring content.
//! - Errors are loud: index out of range (with count), invalid language
//!   (with the valid list), content containing a line that would close
//!   the fence (with the content line number and the offending fence
//!   column).
//! - Every op output re-parses with `Document::parse`.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::codeblock::{
    CODEBLOCK_LANGS, CodeBlockChange, CodeBlockError, codeblock_add, codeblock_add_to_section,
    codeblock_edit, codeblock_remove, codeblocks, is_valid_lang, suggest_lang,
};
use nask_core::edit_ops::SpanOwnership;
use nask_core::parse::Document;
use proptest::prelude::*;

/// Two fenced blocks (rust + mermaid) with a trailing paragraph. Byte
/// layout (verified against pulldown-cmark 0.13.4 OffsetIter):
/// block 1 = [9..33] lines 3-5, content "fn `main()` {}\n";
/// block 2 = [35..58] lines 7-9, content "graph LR\n".
const DOC: &str = "# Notes\n\n```rust\nfn main() {}\n```\n\n```mermaid\ngraph LR\n```\ntail\n";

// ---------------------------------------------------------------------------
// auto-section guard: the managed `## Comments` span is tool-owned —
// codeblock remove/edit must not corrupt the thread. Under the anchored
// markdown grammar a fence inside the span is comment body content, so the
// guard is span containment, not block-shape matching.
// ---------------------------------------------------------------------------

/// The same doc with a fence inside the comment body: the fence is body
/// content, so it is protected like the rest of the span.
const COMMENTS_DOC_WITH_BODY_FENCE: &str = "# Notes\n\n```rust\nfn main() {}\n```\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nhello\n\n```yaml\nkey: value\n```\n";

/// A doc whose comments span is the final section (no ordinary block after
/// it), carrying a body fence as the only fenced block.
const COMMENTS_ONLY_WITH_BODY_FENCE: &str = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nhello\n\n```yaml\nkey: value\n```\n";

/// A doc with a fence inside the comment body followed by an ordinary
/// block, then a managed `## History` terminator. The span ends at the
/// terminator, so the appended bash block sits outside it.
const COMMENTS_BODY_FENCE_THEN_PLAIN: &str = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nhello\n\n```yaml\nkey: value\n```\n\n## History\n\n- 2026-08-06T18:17:53Z created\n\n```bash\nafter comments\n```\n";

/// An empty comments span terminated by a managed heading, with an
/// ordinary yaml fence past the terminator: the terminator is a managed
/// title, so the fence sits outside the span and ops reach it.
const EMPTY_COMMENTS_WITH_LATER_YAML: &str =
    "## Comments\n\n## History\n\n```yaml\nordinary: true\n```\n";

/// A comments span whose content the v2 grammar rejects, terminated by a
/// managed heading, with an ordinary yaml fence past the terminator.
const MALFORMED_COMMENTS_WITH_LATER_YAML: &str = "## Comments\n\nthis is not a canonical element sequence\n\n## History\n\n```yaml\nordinary: true\n```\n";

#[test]
fn codeblock_remove_rejects_a_block_inside_the_comments_span() {
    // Under the anchored-markdown grammar there is no thread fence to
    // match by shape: the whole managed span is protected, so any fence
    // inside it is comment content.
    let blocks = codeblocks(COMMENTS_ONLY_WITH_BODY_FENCE);
    assert_eq!(blocks.len(), 1, "the body fence is the only block");
    assert_eq!(blocks[0].lang, "yaml", "the body fence is a yaml fence");

    let err = codeblock_remove(COMMENTS_ONLY_WITH_BODY_FENCE, 1).expect_err("protected");
    assert!(
        matches!(err, CodeBlockError::ProtectedComments { .. }),
        "got {err:?}"
    );
    let message = err.to_string();
    assert!(message.contains("Comments"), "names the section: {message}");
    assert!(message.contains("comment"), "says why: {message}");

    // The same doc's ordinary block, before the span, keeps working.
    let blocks = codeblocks(COMMENTS_DOC_WITH_BODY_FENCE);
    assert_eq!(
        blocks.len(),
        2,
        "an ordinary rust block plus the body fence"
    );
    codeblock_remove(COMMENTS_DOC_WITH_BODY_FENCE, 1).expect("ordinary block removes");
}

#[test]
fn codeblock_edit_rejects_a_block_inside_the_comments_span() {
    let err = codeblock_edit(
        COMMENTS_ONLY_WITH_BODY_FENCE,
        1,
        Some("yaml"),
        Some("- id: \"c2\"\n"),
    )
    .expect_err("protected");
    assert!(
        matches!(err, CodeBlockError::ProtectedComments { .. }),
        "got {err:?}"
    );
    // Even a no-op edit of a block inside the span is rejected loudly (a
    // later edit could corrupt the comment body and the COMMENTS lint
    // would fire — the guard is unconditional).
    codeblock_edit(COMMENTS_ONLY_WITH_BODY_FENCE, 1, None, None)
        .expect_err("no-op edit also rejected");

    // The ordinary block before the span keeps working.
    codeblock_edit(
        COMMENTS_DOC_WITH_BODY_FENCE,
        1,
        Some("rust"),
        Some("fn g() {}\n"),
    )
    .expect("ordinary edit");
}

#[test]
fn codeblock_ops_allow_fences_past_the_comments_terminator() {
    // Regression guard: the span ends at the section terminator, so a
    // fence after it is ordinary content that ops must still reach.
    let blocks = codeblocks(COMMENTS_BODY_FENCE_THEN_PLAIN);
    assert_eq!(blocks.len(), 2, "the body fence plus the appended block");
    assert_eq!(blocks[0].lang, "yaml", "block 1 is inside the span");
    assert_eq!(blocks[1].lang, "bash", "block 2 is past the terminator");

    let changed = codeblock_edit(
        COMMENTS_BODY_FENCE_THEN_PLAIN,
        2,
        Some("bash"),
        Some("echo hi\n"),
    )
    .expect("post-span block is editable");
    assert!(changed.changed);
    let reparsed = codeblocks(&changed.text);
    assert_eq!(reparsed.len(), 2);
    assert_eq!(reparsed[1].content, "echo hi\n");

    // The block inside the span stays protected on the same doc.
    let err = codeblock_edit(
        COMMENTS_BODY_FENCE_THEN_PLAIN,
        1,
        Some("yaml"),
        Some("- id: \"c2\"\n"),
    )
    .expect_err("block inside the span stays protected");
    assert!(
        matches!(err, CodeBlockError::ProtectedComments { .. }),
        "got {err:?}"
    );
}

#[test]
fn codeblock_remove_allows_a_block_past_the_comments_terminator() {
    // Remove follows the same guard.
    let changed =
        codeblock_remove(COMMENTS_BODY_FENCE_THEN_PLAIN, 2).expect("post-span block is removable");
    assert!(changed.changed);
    assert_eq!(codeblocks(&changed.text).len(), 1);

    // The block inside the span stays protected on the same doc.
    codeblock_remove(COMMENTS_BODY_FENCE_THEN_PLAIN, 1)
        .expect_err("block inside the span stays protected");
}

#[test]
fn append_then_edit_flow_lands_past_a_terminated_comments_span() {
    // Acceptance: with a managed terminator after the span, `codeblock_add`
    // appends past the span and the added block stays editable and
    // removable.
    let source = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nhello\n\n## History\n\n- 2026-08-06T18:17:53Z created\n";
    let added = codeblock_add(source, None, Some("bash"), "echo hi\n")
        .expect("append to a commented doc succeeds");
    let blocks = codeblocks(&added.text);
    assert_eq!(blocks.len(), 1, "the appended bash block");
    assert_eq!(blocks[0].lang, "bash");

    let edited = codeblock_edit(&added.text, 1, Some("bash"), Some("echo changed\n"))
        .expect("appended block is editable");
    assert!(edited.changed);
    assert_eq!(codeblocks(&edited.text)[0].content, "echo changed\n");

    let removed = codeblock_remove(&edited.text, 1).expect("appended block is removable");
    assert_eq!(codeblocks(&removed.text).len(), 0);
}

#[test]
fn append_into_an_unterminated_comments_span_is_refused() {
    // Without a managed terminator the span runs to EOF, so the append
    // insertion point lies inside it: the block would be absorbed by the
    // last body. The add is refused like an in-span edit/remove.
    let err = codeblock_add(
        COMMENTS_ONLY_WITH_BODY_FENCE,
        None,
        Some("bash"),
        "echo hi\n",
    )
    .expect_err("appending into an unterminated span is refused");
    assert!(
        matches!(err, CodeBlockError::ProtectedCommentsAdd),
        "{err:?}"
    );
}

#[test]
fn codeblock_ops_allow_fences_after_an_empty_comments_section() {
    let blocks = codeblocks(EMPTY_COMMENTS_WITH_LATER_YAML);
    assert_eq!(blocks.len(), 1);

    codeblock_edit(
        EMPTY_COMMENTS_WITH_LATER_YAML,
        1,
        Some("yaml"),
        Some("ordinary: changed\n"),
    )
    .expect("yaml outside the empty Comments span is editable");
    codeblock_remove(EMPTY_COMMENTS_WITH_LATER_YAML, 1)
        .expect("yaml outside the empty Comments span is removable");
}

#[test]
fn codeblock_ops_allow_fences_after_a_malformed_comments_section() {
    let blocks = codeblocks(MALFORMED_COMMENTS_WITH_LATER_YAML);
    assert_eq!(blocks.len(), 1);

    codeblock_edit(
        MALFORMED_COMMENTS_WITH_LATER_YAML,
        1,
        Some("yaml"),
        Some("ordinary: changed\n"),
    )
    .expect("yaml outside the malformed Comments span is editable");
    codeblock_remove(MALFORMED_COMMENTS_WITH_LATER_YAML, 1)
        .expect("yaml outside the malformed Comments span is removable");
}

#[test]
fn codeblock_ops_protect_every_fence_inside_the_comments_span() {
    // A yaml fence inside the span is comment body content, not a
    // non-thread block that ops may address: the guard protects it.
    let blocks = codeblocks(COMMENTS_ONLY_WITH_BODY_FENCE);
    assert_eq!(blocks.len(), 1);

    codeblock_edit(
        COMMENTS_ONLY_WITH_BODY_FENCE,
        1,
        Some("yaml"),
        Some("ordinary: changed\n"),
    )
    .expect_err("a yaml fence inside the span is protected");
    codeblock_remove(COMMENTS_ONLY_WITH_BODY_FENCE, 1)
        .expect_err("a yaml fence inside the span is protected");
}

#[test]
fn codeblock_add_refuses_an_index_anchor_inside_the_comments_span() {
    let blocks = codeblocks(COMMENTS_ONLY_WITH_BODY_FENCE);
    assert_eq!(blocks.len(), 1);
    let err = codeblock_add(
        COMMENTS_ONLY_WITH_BODY_FENCE,
        Some(1),
        Some("text"),
        "plain content",
    )
    .expect_err("a before-anchor inside the comments span is refused");
    assert!(
        matches!(err, CodeBlockError::ProtectedCommentsAdd),
        "{err:?}"
    );
}

#[test]
fn codeblock_add_to_section_refuses_the_comments_section() {
    let err = codeblock_add_to_section(
        COMMENTS_ONLY_WITH_BODY_FENCE,
        &["Comments"],
        Some("text"),
        "plain content",
        SpanOwnership::Managed,
    )
    .expect_err("targeting the comments section is refused");
    // The span door: the refused path, the reason, and the one channel
    // comment content is written through.
    assert!(
        matches!(err, CodeBlockError::ProtectedCommentsSpan { .. }),
        "{err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains("cannot write into the managed `## Comments` span")
            && message.contains(r#"["Comments"]"#),
        "{message}"
    );
}

#[test]
fn codeblock_add_after_the_comments_terminator_still_lands() {
    // A document whose comments span ends at a terminator: the append
    // insertion point lies past the span, so the guard must not over-reach.
    let with_terminator = "## Notes\n\n```rust\nfn main() {}\n```\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nhello\n\n## History\n\n- 2026-08-06T18:17:53Z created\n";
    let change = codeblock_add(with_terminator, None, Some("text"), "plain content")
        .expect("appending after the terminator is outside the span");
    assert!(change.text.contains("plain content"), "{:?}", change.text);
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

#[test]
fn codeblocks_lists_fenced_blocks_with_full_metadata() {
    let blocks = codeblocks(DOC);
    assert_eq!(blocks.len(), 2);

    let first = &blocks[0];
    assert_eq!(first.index, 1);
    assert_eq!(first.lang, "rust");
    assert_eq!(first.content, "fn main() {}\n");
    assert_eq!(first.start_line, 3);
    assert_eq!(first.end_line, 5);
    assert_eq!(first.start, 9);
    assert_eq!(first.end, 33);
    assert!(first.closed, "block 1 is properly terminated");

    let second = &blocks[1];
    assert_eq!(second.index, 2);
    assert_eq!(second.lang, "mermaid");
    assert_eq!(second.content, "graph LR\n");
    assert_eq!(second.start_line, 7);
    assert_eq!(second.end_line, 9);
    assert_eq!(second.start, 35);
    assert_eq!(second.end, 58);
    assert!(second.closed);
}

#[test]
fn codeblocks_handles_tilde_fences_and_empty_languages() {
    let doc = "~~~yaml\nkey: value\n~~~\n\n```\nplain\n```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].lang, "yaml");
    assert_eq!(blocks[0].content, "key: value\n");
    assert!(blocks[0].closed);
    assert_eq!(blocks[1].lang, "", "empty info string yields an empty lang");
    assert_eq!(blocks[1].content, "plain\n");
}

#[test]
fn codeblocks_reports_unterminated_fences_as_open() {
    let doc = "intro\n\n```rust\nfn main() {}\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    let block = &blocks[0];
    assert_eq!(block.index, 1);
    assert_eq!(block.lang, "rust");
    assert_eq!(block.content, "fn main() {}\n", "content runs to EOF");
    assert_eq!(block.start_line, 3);
    assert_eq!(block.end_line, 4);
    assert_eq!(block.start, 7);
    assert_eq!(block.end, doc.len());
    assert!(!block.closed, "no closing fence");
}

#[test]
fn a_bare_fence_line_at_eof_is_an_open_block_with_empty_content() {
    // A text whose final bytes are an unpaired bare fence line (no info
    // string, nothing after it) must scan as an open block with empty
    // content: the lone opener line is never its own closing fence, so no
    // content slice may invert on this legal shape.
    for opener in ["```", "~~~", "````", "~~~~"] {
        for trailing in ["", "\n"] {
            let doc = format!("# T\n\ntext\n{opener}{trailing}");
            let blocks = codeblocks(&doc);
            assert_eq!(blocks.len(), 1, "{doc:?}");
            let block = &blocks[0];
            assert_eq!(block.start, doc.find(opener).expect("opener"), "{doc:?}");
            assert_eq!(block.end, doc.len(), "the open block runs to EOF: {doc:?}");
            assert!(!block.closed, "a bare fence at EOF is open: {doc:?}");
            assert_eq!(block.content, "", "empty content: {doc:?}");
            assert_eq!(block.start_line, 4, "{doc:?}");
            assert_eq!(block.end_line, 4, "{doc:?}");
        }
    }

    // An opener with an info string at EOF is the same open shape.
    let doc = "# T\n\ntext\n```rust";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].lang, "rust");
    assert!(!blocks[0].closed);
    assert_eq!(blocks[0].content, "");

    // A bare opener PAIRED by a closer at EOF stays closed with empty
    // content (the well-formed neighbour of the shape above).
    let doc = "# T\n\ntext\n```\n```";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].closed, "the paired bare fence is closed");
    assert_eq!(blocks[0].content, "");
}

#[test]
fn codeblocks_ignores_indented_code_blocks() {
    let doc = "    indented\n\n```rust\na\n```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].lang, "rust");
}

#[test]
fn codeblocks_empty_doc_and_frontmatter_only_yield_no_blocks() {
    assert_eq!(codeblocks(""), [] as [nask_core::codeblock::CodeBlock; 0]);
    assert_eq!(
        codeblocks("---\ntitle: x\n---\n"),
        [] as [nask_core::codeblock::CodeBlock; 0]
    );
}

#[test]
fn codeblocks_lang_is_first_info_token() {
    let doc = "```rust,ignore extra\ncode\n```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].lang, "rust,ignore");
    assert_eq!(blocks[0].content, "code\n");
}

#[test]
fn codeblocks_line_numbers_follow_the_document() {
    // A frontmatter block shifts every line number.
    let doc = "---\nid: x\n---\n# T\n\n```rust\na\n```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].start_line, 6, "fence on line 6");
    assert_eq!(blocks[0].end_line, 8, "closing fence on line 8");
}

#[test]
fn codeblocks_content_is_raw_bytes_between_the_fences() {
    // Trailing whitespace on the closing-fence line is part of the block
    // range but not of the content.
    let doc = "```rust\ncode\n```   \n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].content, "code\n");
    assert_eq!(
        blocks[0].end,
        doc.len() - 1,
        "range ends after the trailing spaces, before the line ending"
    );
    assert!(blocks[0].closed);
}

// ---------------------------------------------------------------------------
// Language list + suggestion
// ---------------------------------------------------------------------------

#[test]
fn language_list_contains_the_curated_set() {
    let expected = [
        "rust",
        "python",
        "sh",
        "bash",
        "yaml",
        "json",
        "toml",
        "markdown",
        "text",
        "mermaid",
        "katex",
        "math",
        "plantuml",
        "gantt",
        "sql",
        "go",
        "typescript",
        "javascript",
        "html",
        "css",
        "dockerfile",
        "makefile",
    ];
    assert_eq!(CODEBLOCK_LANGS, expected);
    assert!(is_valid_lang("rust"));
    assert!(is_valid_lang("text"));
    assert!(!is_valid_lang("cobol"));
    assert!(!is_valid_lang("Rust"), "matching is exact, no case folding");
}

#[test]
fn suggest_lang_heuristics_cover_json_yaml_rust_sh_html_and_none() {
    assert_eq!(suggest_lang("{\n  \"a\": 1\n}"), Some("json"));
    assert_eq!(suggest_lang("name: value\nother: 2\n"), Some("yaml"));
    assert_eq!(suggest_lang("fn main() {\n}\n"), Some("rust"));
    assert_eq!(suggest_lang("let x = 1;\n"), Some("rust"));
    assert_eq!(suggest_lang("a -> b\n"), Some("rust"));
    assert_eq!(suggest_lang("#!/bin/sh\nset -e\n"), Some("sh"));
    assert_eq!(suggest_lang("<div>\n</div>\n"), Some("html"));
    assert_eq!(suggest_lang(""), None);
    assert_eq!(suggest_lang("plain prose\n"), None);
    assert_eq!(
        suggest_lang("```\n"),
        None,
        "a fence line alone suggests nothing"
    );
}

// ---------------------------------------------------------------------------
// codeblock_add
// ---------------------------------------------------------------------------

#[test]
fn add_appends_at_end_with_blank_line_separator() {
    let out = codeblock_add(DOC, None, Some("python"), "print(1)\n").expect("add");
    assert_eq!(
        out.text,
        format!("{DOC}\n```python\nprint(1)\n```\n"),
        "appended block separated by a blank line"
    );
    assert_eq!(out.index, 3);
    assert_eq!(out.lang, "python");
    assert!(!out.suggested);
    assert_eq!(out.suggestion, None);
    assert!(out.changed);
}

#[test]
fn add_appends_to_doc_without_trailing_newline() {
    let doc = "# Notes\n\n```rust\nfn main() {}\n```\n\n```mermaid\ngraph LR\n```\ntail";
    let out = codeblock_add(doc, None, Some("python"), "x\n").expect("add");
    assert_eq!(
        out.text,
        format!("{doc}\n\n```python\nx\n```\n"),
        "block starts on its own line"
    );
    assert_eq!(out.index, 3);
}

#[test]
fn add_inserts_before_index() {
    let out = codeblock_add(DOC, Some(1), Some("python"), "x").expect("add");
    assert_eq!(
        out.text,
        "# Notes\n\n```python\nx\n```\n```rust\nfn main() {}\n```\n\n```mermaid\ngraph LR\n```\ntail\n"
    );
    assert_eq!(out.index, 1, "new block becomes index 1");
    // The original blocks keep their content.
    let blocks = codeblocks(&out.text);
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0].lang, "python");
    assert_eq!(blocks[1].lang, "rust");
    assert_eq!(blocks[2].lang, "mermaid");
}

#[test]
fn add_to_empty_doc_creates_a_standalone_block() {
    let out = codeblock_add("", None, Some("rust"), "fn main() {}").expect("add");
    assert_eq!(out.text, "```rust\nfn main() {}\n```\n");
    assert_eq!(out.index, 1);
}

#[test]
fn add_allows_empty_content() {
    let out = codeblock_add(DOC, None, Some("python"), "").expect("add");
    assert_eq!(out.text, format!("{DOC}\n```python\n```\n"));
}

#[test]
fn add_defaults_lang_to_text_when_omitted_and_unsuggested() {
    let out = codeblock_add(DOC, None, None, "hello world").expect("add");
    assert_eq!(out.lang, "text");
    assert!(!out.suggested);
    assert_eq!(out.suggestion, None);
    assert!(out.text.ends_with("```text\nhello world\n```\n"));
}

#[test]
fn add_suggests_lang_from_content_when_omitted() {
    let out = codeblock_add(DOC, None, None, "fn main() {\n}").expect("add");
    assert_eq!(out.lang, "rust");
    assert!(out.suggested);
    assert_eq!(out.suggestion, Some("rust".to_string()));
    assert!(out.text.ends_with("```rust\nfn main() {\n}\n```\n"));
}

// ---------------------------------------------------------------------------
// section-targeted add: a section path places the block at the end of the
// target section; append-at-end stays the default
// ---------------------------------------------------------------------------

#[test]
fn add_to_section_places_the_block_at_the_section_end() {
    let doc = "# Root\n\nIntro.\n\n## Alpha\n\nalpha text\n\n## Beta\n\nbeta text\n";
    let change = nask_core::codeblock::codeblock_add_to_section(
        doc,
        &["Alpha"],
        Some("rust"),
        "fn main() {}\n",
        SpanOwnership::Managed,
    )
    .expect("section add");
    assert!(change.changed);
    assert!(
        change
            .text
            .contains("## Alpha\n\nalpha text\n\n```rust\nfn main() {}\n```\n\n## Beta"),
        "the block lands at the end of Alpha, before Beta:\n{}",
        change.text
    );
    assert_eq!(change.index, 1, "it is the first block");
    assert_eq!(nask_core::codeblock::codeblocks(&change.text).len(), 1);
    let parsed = Document::parse(&change.text).expect("output re-parses");
    assert!(parsed.body.contains("```rust"));
}

#[test]
fn add_to_section_reports_the_index_in_document_order() {
    let doc = "# Root\n\n```yaml\nold: 1\n```\n\n## Alpha\n\nalpha\n\n## Beta\n\nbeta\n";
    let change = nask_core::codeblock::codeblock_add_to_section(
        doc,
        &["Alpha"],
        Some("rust"),
        "fn main() {}\n",
        SpanOwnership::Managed,
    )
    .expect("section add");
    // The yaml block is block 1; the new rust block lands in Alpha → 2.
    assert_eq!(change.index, 2, "document-order index");
    assert_eq!(nask_core::codeblock::codeblocks(&change.text).len(), 2);
}

#[test]
fn add_to_section_unknown_section_is_loud() {
    let doc = "# Root\n\nIntro.\n";
    let err = nask_core::codeblock::codeblock_add_to_section(
        doc,
        &["Nope"],
        Some("rust"),
        "x",
        SpanOwnership::Managed,
    )
    .expect_err("unknown section");
    assert!(
        matches!(err, CodeBlockError::SectionNotFound(_)),
        "expected SectionNotFound, got {err:?}"
    );
}

#[test]
fn add_rejects_invalid_lang_with_valid_list() {
    let error = codeblock_add(DOC, None, Some("cobol"), "x").expect_err("invalid lang");
    match error {
        CodeBlockError::InvalidLang { lang, valid } => {
            assert_eq!(lang, "cobol");
            for expected in ["rust", "python", "yaml", "text", "makefile"] {
                assert!(
                    valid.contains(expected),
                    "valid list misses {expected}: {valid}"
                );
            }
        }
        other => panic!("expected InvalidLang, got {other:?}"),
    }
}

#[test]
fn add_rejects_closing_fence_line_naming_the_content_line() {
    let error =
        codeblock_add(DOC, None, Some("rust"), "line1\n```\nline3").expect_err("closing fence");
    assert_eq!(
        error,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 0 },
        "content line 2 would close the fence at column 0"
    );
    // An indented closing fence (up to 3 spaces) is caught too.
    let indented =
        codeblock_add(DOC, None, Some("rust"), "a\n   ```\nb").expect_err("indented close");
    assert_eq!(
        indented,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 3 }
    );
    // A longer fence (4 backticks) closes a ```-fenced block as well.
    let longer = codeblock_add(DOC, None, Some("rust"), "a\n````\nb").expect_err("4-tick close");
    assert_eq!(
        longer,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 0 }
    );
    // A fence with trailing text is content, not a closing fence.
    assert!(codeblock_add(DOC, None, Some("rust"), "a\n```python\nb").is_ok());
}

#[test]
fn add_index_out_of_range_reports_the_count() {
    let error = codeblock_add(DOC, Some(3), Some("rust"), "x").expect_err("index 3 of 2");
    assert_eq!(
        error,
        CodeBlockError::IndexOutOfRange { index: 3, count: 2 }
    );
    let zero = codeblock_add(DOC, Some(0), Some("rust"), "x").expect_err("index 0");
    assert_eq!(zero, CodeBlockError::IndexOutOfRange { index: 0, count: 2 });
    let empty = codeblock_add("", Some(1), Some("rust"), "x").expect_err("index 1 of 0");
    assert_eq!(
        empty,
        CodeBlockError::IndexOutOfRange { index: 1, count: 0 }
    );
}

// ---------------------------------------------------------------------------
// codeblock_edit
// ---------------------------------------------------------------------------

#[test]
fn edit_changes_lang_only_keeping_content_byte_identical() {
    let out = codeblock_edit(DOC, 1, Some("text"), None).expect("edit lang");
    assert_eq!(
        out.text,
        "# Notes\n\n```text\nfn main() {}\n```\n\n```mermaid\ngraph LR\n```\ntail\n"
    );
    assert_eq!(out.lang, "text");
    assert!(out.changed);
    let blocks = codeblocks(&out.text);
    assert_eq!(blocks[0].content, "fn main() {}\n", "content untouched");
    assert_eq!(blocks[1].lang, "mermaid", "other block untouched");
}

#[test]
fn edit_changes_content_only_keeping_lang() {
    let out = codeblock_edit(DOC, 1, None, Some("let x = 1;\n")).expect("edit content");
    assert_eq!(out.lang, "rust", "lang kept when content changes");
    assert_eq!(
        out.text,
        "# Notes\n\n```rust\nlet x = 1;\n```\n\n```mermaid\ngraph LR\n```\ntail\n"
    );
}

#[test]
fn edit_noop_returns_input_byte_identical() {
    let out = codeblock_edit(DOC, 1, Some("rust"), Some("fn main() {}\n")).expect("noop");
    assert!(!out.changed);
    assert_eq!(out.text, DOC, "no-op edit is byte-identical");
}

#[test]
fn edit_suggests_lang_from_new_content_when_omitted() {
    let out = codeblock_edit(DOC, 1, None, Some("{\"a\": 1}\n")).expect("edit with suggestion");
    assert_eq!(out.lang, "json");
    assert!(out.suggested);
    assert_eq!(out.suggestion, Some("json".to_string()));
    assert_eq!(
        out.text,
        "# Notes\n\n```json\n{\"a\": 1}\n```\n\n```mermaid\ngraph LR\n```\ntail\n"
    );
}

#[test]
fn edit_empty_content_empties_the_block() {
    let out = codeblock_edit(DOC, 1, None, Some("")).expect("empty content");
    assert_eq!(
        out.text,
        "# Notes\n\n```rust\n```\n\n```mermaid\ngraph LR\n```\ntail\n"
    );
    assert!(out.changed);
}

#[test]
fn edit_preserves_the_target_fence_style() {
    // ~~~ fences keep their tilde fence.
    let doc = "~~~yaml\nkey: value\n~~~\n";
    let out = codeblock_edit(doc, 1, None, Some("x: 1\n")).expect("edit tilde block");
    assert_eq!(out.text, "~~~yaml\nx: 1\n~~~\n");
    // 4-backtick fences keep their length, so ` ``` ` lines in the new
    // content are legal.
    let doc4 = "````rust\ncode\n````\n";
    let out4 = codeblock_edit(doc4, 1, None, Some("```\nmore\n")).expect("edit 4-tick block");
    assert_eq!(out4.text, "````rust\n```\nmore\n````\n");
}

#[test]
fn edit_unterminated_block_replaces_content_to_eof() {
    let doc = "```rust\nfn main() {}\n";
    let content_only = codeblock_edit(doc, 1, None, Some("let x = 1;\n")).expect("content");
    assert_eq!(content_only.text, "```rust\nlet x = 1;\n");
    let lang_only = codeblock_edit(doc, 1, Some("text"), None).expect("lang");
    assert_eq!(lang_only.text, "```text\nfn main() {}\n");
}

#[test]
fn edit_index_out_of_range_reports_the_count() {
    let error = codeblock_edit(DOC, 5, Some("text"), None).expect_err("index 5 of 2");
    assert_eq!(
        error,
        CodeBlockError::IndexOutOfRange { index: 5, count: 2 }
    );
    let zero = codeblock_edit(DOC, 0, None, Some("x")).expect_err("index 0");
    assert_eq!(zero, CodeBlockError::IndexOutOfRange { index: 0, count: 2 });
}

#[test]
fn edit_rejects_invalid_lang_and_closing_fence_lines() {
    let lang = codeblock_edit(DOC, 1, Some("cobol"), None).expect_err("invalid lang");
    assert!(matches!(lang, CodeBlockError::InvalidLang { .. }));
    let fence = codeblock_edit(DOC, 1, None, Some("a\n```\nb")).expect_err("closing fence");
    assert_eq!(
        fence,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 0 }
    );
}

// ---------------------------------------------------------------------------
// codeblock_remove
// ---------------------------------------------------------------------------

#[test]
fn remove_mid_doc_keeps_one_blank_line_between_neighbors() {
    let doc = "intro\n\n```rust\na\n```\n\ntail\n";
    let out = codeblock_remove(doc, 1).expect("remove");
    assert_eq!(out.text, "intro\n\ntail\n", "neighbors stay separated");
    assert!(out.changed);
    assert_eq!(
        codeblocks(&out.text),
        [] as [nask_core::codeblock::CodeBlock; 0]
    );
}

#[test]
fn remove_at_end_of_doc() {
    let doc = "intro\n\n```rust\na\n```\n";
    let out = codeblock_remove(doc, 1).expect("remove");
    assert_eq!(out.text, "intro\n\n");
}

#[test]
fn remove_adjacent_blocks_keeps_the_survivor() {
    let doc = "```rust\na\n```\n```python\nb\n```\n";
    let out = codeblock_remove(doc, 1).expect("remove");
    assert_eq!(out.text, "```python\nb\n```\n");
}

#[test]
fn remove_block_at_doc_start_followed_by_paragraph() {
    let doc = "```rust\na\n```\n\npara\n";
    let out = codeblock_remove(doc, 1).expect("remove");
    assert_eq!(out.text, "para\n");
}

#[test]
fn remove_second_of_two_blocks() {
    let out = codeblock_remove(DOC, 2).expect("remove");
    assert_eq!(out.text, "# Notes\n\n```rust\nfn main() {}\n```\n\ntail\n");
}

#[test]
fn remove_single_block_doc_yields_empty() {
    let doc = "```rust\na\n```";
    let out = codeblock_remove(doc, 1).expect("remove");
    assert_eq!(out.text, "");
}

#[test]
fn remove_index_out_of_range_reports_the_count() {
    let error = codeblock_remove(DOC, 3).expect_err("index 3 of 2");
    assert_eq!(
        error,
        CodeBlockError::IndexOutOfRange { index: 3, count: 2 }
    );
}

// ---------------------------------------------------------------------------
// Cross-cutting guarantees
// ---------------------------------------------------------------------------

#[test]
fn ops_keep_frontmatter_byte_identical() {
    let doc = "---\ntitle: T\n---\n\n# T\n\n```rust\na\n```\n";
    let fm_end = doc.find("---\n\n").expect("frontmatter close") + 5;
    let fm = &doc[..fm_end];

    let added = codeblock_add(doc, None, Some("python"), "x").expect("add");
    assert_eq!(&added.text[..fm_end], fm);
    let edited = codeblock_edit(doc, 1, Some("text"), Some("b\n")).expect("edit");
    assert_eq!(&edited.text[..fm_end], fm);
    let removed = codeblock_remove(doc, 1).expect("remove");
    assert_eq!(&removed.text[..fm_end], fm);
}

#[test]
fn every_op_output_reparses() {
    // Deterministic cross-product: every fixture × every op either fails
    // loudly or produces a document that re-parses.
    let fixtures = [
        "",
        "intro\n\n```rust\na\n```\n",
        "```rust\na\n```\n",
        "```rust\na\n```\n```python\nb\n```\n",
        "# T\n\n~~~yaml\nk: v\n~~~\n\ntail\n",
        "```rust\nunterminated",
        "---\ntitle: T\n---\n\n```rust\na\n```\n",
        "para without newline",
    ];
    for fixture in fixtures {
        let results: [Result<CodeBlockChange, CodeBlockError>; 6] = [
            codeblock_add(fixture, None, Some("rust"), "x"),
            codeblock_add(fixture, Some(1), None, "fn f() {}"),
            codeblock_edit(fixture, 1, Some("text"), None),
            codeblock_edit(fixture, 1, None, Some("a: 1\n")),
            codeblock_remove(fixture, 1),
            codeblock_edit(fixture, 2, Some("json"), Some("{}")),
        ];
        for result in results {
            match result {
                Ok(out) => assert!(
                    Document::parse(&out.text).is_ok(),
                    "output must re-parse; fixture {fixture:?} produced {out:?}"
                ),
                Err(CodeBlockError::IndexOutOfRange { .. }) => {}
                Err(other) => panic!("unexpected loud error {other:?} for fixture {fixture:?}"),
            }
        }
    }
}

#[test]
fn codeblocks_and_ops_agree_on_indexes() {
    // After any successful op the block indices are 1..=count again.
    let out = codeblock_add(DOC, Some(2), Some("sql"), "SELECT 1;\n").expect("insert");
    let blocks = codeblocks(&out.text);
    let langs: Vec<&str> = blocks.iter().map(|b| b.lang.as_str()).collect();
    assert_eq!(langs, ["rust", "sql", "mermaid"]);
    for (position, block) in blocks.iter().enumerate() {
        assert_eq!(block.index, position + 1);
    }
}

// ---------------------------------------------------------------------------
// Fenced-code edge matrix: fence in blockquote, fence in list item,
// long-outer fence wrapping short-inner, unbalanced closers, info strings
// containing backticks. Each row pins the scanner's DETERMINISTIC output;
// rows where the scanner diverges from CommonMark carry the divergence
// note.
// ---------------------------------------------------------------------------

/// A single matrix row: the input document and the expected scan summary
/// (`lang`, `closed`) for each detected block, in order.
struct FenceCase {
    name: &'static str,
    doc: &'static str,
    expected: &'static [(&'static str, bool)],
    /// `CommonMark` divergence, if any.
    divergence: Option<&'static str>,
}

const FENCE_MATRIX: &[FenceCase] = &[
    FenceCase {
        name: "fence-inside-blockquote",
        // CommonMark §4.5 + §5.1: a blockquote's `>` prefix is stripped
        // before block parsing, so this IS a closed fenced code block with
        // lang `rust`, content `code\n`; close detection strips the `> `
        // container prefix.
        doc: "> ```rust\n> code\n> ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-inside-nested-blockquote",
        // Two nested blockquote markers per line (`> > `); both levels are
        // container markers and both are stripped.
        doc: "> > ```rust\n> > code\n> > ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-inside-blockquote-no-marker-space",
        // `>` with no following space (CommonMark §5.1 marker form (b)); the
        // bare `>` is the marker and `code` is the content.
        doc: ">```rust\n>code\n>```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-inside-blockquote-with-tab-marker",
        // `>` followed by a tab: the tab is the delimiter, not content.
        doc: ">\t```rust\n>\tcode\n>\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tilde-fence-inside-blockquote",
        // Tilde fences close inside a blockquote the same way as backticks.
        doc: "> ~~~rust\n> code\n> ~~~\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "blockquote-fence-with-inner-marker-content",
        // The content line starts with `> ` one level DEEPER than the
        // container: only the container's `>` marker is stripped, the inner
        // `> ` is literal code (CommonMark §5.1 container stripping is
        // per-level, not greedy).
        doc: "> ```rust\n> > git log\n> ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "blockquote-fence-inside-list-item",
        // A blockquote-fenced block inside a list item: the blockquote
        // marker is stripped; the list-item indentation stays (the scanner's
        // pinned verbatim-indent convention for list fences).
        doc: "- item\n\n  > ```rust\n  > code\n  > ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-inside-list-item",
        // A fenced block inside a list item is dropped into content
        // verbatim; the block is closed and lang is `rust`.
        doc: "- item\n\n  ```rust\n  code\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-2level-list-4pad",
        // A closing fence padded to the item content column
        // (>= 4 spaces for list depth >= 2) is a normal closing fence —
        // CommonMark §4.5 §2.2 (the opener's N-space padding is stripped
        // before fence parsing) + pulldown-cmark 0.13.4 oracle (closed).
        doc: "- a\n  - b\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-ordered-list-3col-1pad",
        // Ordered-list item (3-col marker `1. `) padded to 4: closes.
        doc: "1. a\n 1. b\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-3level-list-6pad",
        // 3-level nested item, 6-space padding: closes.
        doc: "- a\n  - b\n    - c\n\n      ```rust\n      code\n      ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Boundary rows: after the list container strips the item's
    // content-column padding, CommonMark §4.5 allows up to THREE more
    // spaces on the closing fence — a closer padded in (w, w+3] closes.
    FenceCase {
        name: "fence-in-2level-list-4pad-closer-w1",
        doc: "- a\n  - b\n\n    ```rust\n    code\n     ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-2level-list-4pad-closer-w3",
        doc: "- a\n  - b\n\n    ```rust\n    code\n       ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-2space-list-closer-w2",
        // w=2 opener with a w+2 (4-space) closer: closes (§4.5 residual).
        doc: "- item\n\n  ```rust\n  code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-3level-list-6pad-closer-w1",
        doc: "- a\n  - b\n    - c\n\n      ```rust\n      code\n       ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "fence-in-3level-list-6pad-closer-w3",
        doc: "- a\n  - b\n    - c\n\n      ```rust\n      code\n         ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Sentinel: a closer padded w+4 is CONTENT, not a closer (matches the
    // pulldown oracle — the block stays unterminated, closer swallowed).
    FenceCase {
        name: "fence-in-2level-list-4pad-closer-w4-content",
        doc: "- a\n  - b\n\n    ```rust\n    code\n        ```\n",
        expected: &[("rust", false)],
        divergence: None,
    },
    FenceCase {
        name: "long-outer-fence-wraps-short-inner",
        // A 4-backtick outer fence wrapping a triple-backtick inner fence:
        // the inner ``` is content, CommonMark §4.4.
        doc: "````rust\na ```inner``` b\n````\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "unbalanced-closer-runs-to-eof",
        // The second ``` opens a block that never closes (runs to EOF).
        doc: "```rust\ncode\n```\n\ntext\n\n```\n",
        expected: &[("rust", true), ("", false)],
        divergence: None,
    },
    FenceCase {
        name: "info-string-with-backtick",
        // A backtick inside the info string is NOT a valid opener for a
        // backtick fence (CommonMark §4.4 — info string may not contain
        // backticks); the third line's bare ``` opens an unterminated
        // block.
        doc: "```ru`st\ncode\n```\n",
        expected: &[("", false)],
        divergence: None,
    },
];

#[test]
fn fenced_code_edge_matrix_pins_scanner_behavior() {
    for case in FENCE_MATRIX {
        let blocks = codeblocks(case.doc);
        let summary: Vec<(String, bool)> = blocks
            .iter()
            .map(|block| (block.lang.clone(), block.closed))
            .collect();
        let expected: Vec<(String, bool)> = case
            .expected
            .iter()
            .map(|(lang, closed)| (lang.to_string(), *closed))
            .collect();
        assert_eq!(
            summary, expected,
            "{}:\n input: {:?}\n divergence: {:?}",
            case.name, case.doc, case.divergence
        );
    }
}

#[test]
fn deep_list_fenced_blocks_scan_closed_keeping_padding_verbatim() {
    // Conformance: >= 4-space-padded closing fences (list
    // depth >= 2) scan closed, with the item padding kept verbatim in
    // content (the scanner's list-fence convention — CommonMark §4.5 strips
    // the opener's N-space padding before fence parsing; pulldown 0.13.4
    // closes pads in [w, w+3] and keeps w+4 as content).
    let cases: &[(&str, &str)] = &[
        // 2-level bullet, 4-space padding (exact pad w).
        (
            "- a\n  - b\n\n    ```rust\n    code\n    ```\n",
            "    code\n",
        ),
        // Ordered list (3-col `1. `) + 1 pad = 4-space padding.
        (
            "1. a\n 1. b\n\n    ```rust\n    code\n    ```\n",
            "    code\n",
        ),
        // 3-level bullet, 6-space padding (exact pad w).
        (
            "- a\n  - b\n    - c\n\n      ```rust\n      code\n      ```\n",
            "      code\n",
        ),
        // Boundary: closer padded w+1..w+3 still closes with
        // the same verbatim inner content (the closer is not swallowed).
        (
            "- a\n  - b\n\n    ```rust\n    code\n     ```\n",
            "    code\n",
        ),
        (
            "- a\n  - b\n\n    ```rust\n    code\n       ```\n",
            "    code\n",
        ),
        (
            "- a\n  - b\n    - c\n\n      ```rust\n      code\n       ```\n",
            "      code\n",
        ),
        (
            "- a\n  - b\n    - c\n\n      ```rust\n      code\n         ```\n",
            "      code\n",
        ),
        ("- item\n\n  ```rust\n  code\n    ```\n", "  code\n"),
        // Tab-sublist opener (content column 6) with space closers at the
        // boundary and the `\t  `/`\t   ` tab remainders: pulldown closes
        // all four, and the opener-relative floor must match.
        (
            "- a\n\t- b\n\n\t\t```rust\n\t\tcode\n      ```\n",
            "\t\tcode\n",
        ),
        (
            "- a\n\t- b\n\n\t\t```rust\n\t\tcode\n       ```\n",
            "\t\tcode\n",
        ),
        (
            "- a\n\t- b\n\n\t\t```rust\n\t\tcode\n\t  ```\n",
            "\t\tcode\n",
        ),
        (
            "- a\n\t- b\n\n\t\t```rust\n\t\tcode\n\t   ```\n",
            "\t\tcode\n",
        ),
    ];
    for (doc, expected_content) in cases {
        let blocks = codeblocks(doc);
        assert_eq!(blocks.len(), 1, "one block for {doc:?}");
        assert_eq!(blocks[0].lang, "rust", "lang for {doc:?}");
        assert!(blocks[0].closed, "closed for {doc:?}");
        assert_eq!(blocks[0].content, *expected_content, "content for {doc:?}");
    }

    // Sentinel: a closer padded at w+4 is CONTENT (matches the oracle) — the block
    // stays unterminated and the w+4-padded row is swallowed into content.
    let w4_content = "- a\n  - b\n\n    ```rust\n    code\n        ```\n";
    let blocks = codeblocks(w4_content);
    assert_eq!(blocks.len(), 1);
    assert!(!blocks[0].closed, "w+4 closer is content, not a closer");
    assert!(
        blocks[0].content.contains("```"),
        "w+4-closer row swallowed as content: {:?}",
        blocks[0].content
    );

    // 2-pad control stays closed.
    let control = "- item\n\n  ```rust\n  code\n  ```\n";
    let blocks = codeblocks(control);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].closed);
    assert_eq!(blocks[0].content, "  code\n");
}

// ---------------------------------------------------------------------------
// Closer oracle matrix (21 rows): closing-fence recognition RELATIVE TO THE
// CONTAINING BLOCK — after the blockquote/list-item chain is stripped (tabs
// expanded to CommonMark §2 stops with remainders carried), the fence may be
// preceded by fewer than four columns of indentation (pulldown-cmark 0.13.4
// `scan_containers` plus the ≥4-column indented-code gate; commonmark.js
// `indent <= 3`). Rows below are the recorded oracle outcomes: tab-led
// closers and the two `>[space]+tab` blockquote corners close; the
// space-only pins stay closed. The basis is the container strip: an
// opener-column floor would under-close closers whose column is below the
// opener's (see the regression matrix below).
// ---------------------------------------------------------------------------

const CONTAINER_RELATIVE_ORACLE_MATRIX: &[FenceCase] = &[
    // Top-level floors: ≤ 3 columns close; 4 spaces or a leading tab are
    // content (the block stays unterminated, the line swallowed).
    FenceCase {
        name: "top-sp3-closes",
        doc: "```rust\ncode\n   ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "top-sp4-is-content",
        doc: "```rust\ncode\n    ```\n",
        expected: &[("rust", false)],
        divergence: None,
    },
    FenceCase {
        name: "top-tab-is-content",
        doc: "```rust\ncode\n\t```\n",
        expected: &[("rust", false)],
        divergence: None,
    },
    // w = 4 (2-level bullet): a tab-led closer at raw column 4
    // (column 4 == opener column 4) closes.
    FenceCase {
        name: "w4-tab-closer",
        doc: "- a\n  - b\n\n    ```rust\n    code\n\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Tab + 1..3 spaces: columns 5..7, still inside [4, 7].
    FenceCase {
        name: "w4-tab-1sp-closer",
        doc: "- a\n  - b\n\n    ```rust\n    code\n\t ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "w4-tab-2sp-closer",
        doc: "- a\n  - b\n\n    ```rust\n    code\n\t  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "w4-tab-3sp-closer",
        doc: "- a\n  - b\n\n    ```rust\n    code\n\t   ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // 3 spaces + tab: the tab advances 3 → 4 (next tab stop) → closes.
    FenceCase {
        name: "w4-3sp-tab-closer",
        doc: "- a\n  - b\n\n    ```rust\n    code\n   \t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Past the band: tab + 4 spaces → column 8 (w+4) and two tabs →
    // column 8 are content (both oracles agree).
    FenceCase {
        name: "w4-tab-4sp-is-content",
        doc: "- a\n  - b\n\n    ```rust\n    code\n\t    ```\n",
        expected: &[("rust", false)],
        divergence: None,
    },
    FenceCase {
        name: "w4-2tab-is-content",
        doc: "- a\n  - b\n\n    ```rust\n    code\n\t\t```\n",
        expected: &[("rust", false)],
        divergence: None,
    },
    // Tab-indented item and tab-indented sublist: opener column 4 / 8,
    // tab-led closer lands on the same column → closes.
    FenceCase {
        name: "tab-indented-item-tab-closer",
        doc: "- a\n\n\t```rust\n\tcode\n\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tab-indented-sublist-tab-closer",
        doc: "- a\n\t- b\n\n\t\t```rust\n\t\tcode\n\t\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Blockquote corners: `>` + space(s) + tab in the marker area. The tab
    // stops from the RAW line (commonmark.js model), so the fence column is
    // 4 — inside the band — and both close; a marker strip that keeps the
    // bare tab would not.
    FenceCase {
        name: "bq-1sp-tab-corner-closer",
        doc: "> ```rust\n> code\n> \t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq-2sp-tab-corner-closer",
        doc: "> ```rust\n> code\n>  \t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Regression pins: `>` + tab marker and nested quote close as well.
    FenceCase {
        name: "bq-tab-marker-closer",
        doc: ">\t```rust\n>\tcode\n>\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq2-tab-marker-closer",
        doc: "> >\t```rust\n> >\tcode\n> >\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Space-only pins: unchanged by the column model.
    FenceCase {
        name: "pin-2level-list-4pad",
        doc: "- a\n  - b\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "pin-w2-closer-w+2",
        doc: "- item\n\n  ```rust\n  code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "pin-w6-closer-w+3",
        doc: "- a\n  - b\n    - c\n\n      ```rust\n      code\n         ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "pin-list-quote-floor",
        doc: "- item\n\n  > ```rust\n  > code\n  > ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "pin-fence-in-list-item",
        doc: "- item\n\n  ```rust\n  code\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
];

#[test]
fn closer_oracle_matrix_pins_all_21_rows() {
    assert_eq!(
        CONTAINER_RELATIVE_ORACLE_MATRIX.len(),
        21,
        "the recorded oracle matrix has 21 rows"
    );
    for case in CONTAINER_RELATIVE_ORACLE_MATRIX {
        let blocks = codeblocks(case.doc);
        let summary: Vec<(String, bool)> = blocks
            .iter()
            .map(|block| (block.lang.clone(), block.closed))
            .collect();
        let expected: Vec<(String, bool)> = case
            .expected
            .iter()
            .map(|(lang, closed)| (lang.to_string(), *closed))
            .collect();
        assert_eq!(
            summary, expected,
            "{}:\n input: {:?}\n divergence: {:?}",
            case.name, case.doc, case.divergence
        );
    }
}

#[test]
fn closer_oracle_rows_exclude_the_closer_verbatim() {
    // The closer is recognized relative to its container, so it leaves
    // `content` (with the raw padding kept verbatim — the scanner's
    // list-fence convention).
    let cases: &[(&str, &str)] = &[
        ("```rust\ncode\n   ```\n", "code\n"),
        ("- a\n  - b\n\n    ```rust\n    code\n\t```\n", "    code\n"),
        (
            "- a\n  - b\n\n    ```rust\n    code\n   \t```\n",
            "    code\n",
        ),
        ("- a\n\n\t```rust\n\tcode\n\t```\n", "\tcode\n"),
        (
            "- a\n\t- b\n\n\t\t```rust\n\t\tcode\n\t\t```\n",
            "\t\tcode\n",
        ),
        ("> ```rust\n> code\n> \t```\n", "code\n"),
        ("> ```rust\n> code\n>  \t```\n", "code\n"),
    ];
    for (doc, expected_content) in cases {
        let blocks = codeblocks(doc);
        assert_eq!(blocks.len(), 1, "one block for {doc:?}");
        assert_eq!(blocks[0].lang, "rust", "lang for {doc:?}");
        assert!(blocks[0].closed, "closed for {doc:?}");
        assert_eq!(blocks[0].content, *expected_content, "content for {doc:?}");
    }
}

// ---------------------------------------------------------------------------
// Regression matrix (21 rows): an opener-relative band
// (`[opener_column, opener_column + 3]`) under-closes valid closers whose
// fence column sits BELOW the opener's; the CONTAINER strip is the basis.
// Every row below is closed in pulldown and must stay closed under the
// container-relative model. Row names and fixtures are the differential
// record.
// ---------------------------------------------------------------------------

const CONTAINER_RELATIVE_REGRESSION_MATRIX: &[FenceCase] = &[
    // Top-level 3-space opener with 0/1/2-space closers (opener column 3,
    // closer columns 0..2): the floor rejected all three.
    FenceCase {
        name: "top3-closer-empty",
        doc: "   ```rust\n   code\n```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "top3-closer-1sp",
        doc: "   ```rust\n   code\n ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "top3-closer-2sp",
        doc: "   ```rust\n   code\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Tab-indented item (opener column 4): 2/3-space closers (columns 2/3).
    FenceCase {
        name: "tab-item-closer-2sp",
        doc: "- a\n\n\t```rust\n\tcode\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tab-item-closer-3sp",
        doc: "- a\n\n\t```rust\n\tcode\n   ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Blockquote marker-form variants: `> ` opener with a bare-`>` closer,
    // `>` opener with `>\t `, and the `>\t` opener with bare/1sp/2sp closers.
    FenceCase {
        name: "bq-space-bare-closer",
        doc: "> ```rust\n> code\n>```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq-bare-tab-space-closer",
        doc: ">```rust\n>code\n>\t ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq-tab-bare-closer",
        doc: ">\t```rust\n>\tcode\n>```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq-tab-1sp-closer",
        doc: ">\t```rust\n>\tcode\n> ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq-tab-2sp-closer",
        doc: ">\t```rust\n>\tcode\n>  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Two-level quotes: bare-marker closers at both spacings.
    FenceCase {
        name: "bq2-space-bare-closer",
        doc: "> > ```rust\n> > code\n> >```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "bq2-tab-bare-closer",
        doc: "> >\t```rust\n> >\tcode\n> >```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Indented blockquote (opener column 4): mixed marker forms with 0/1/2
    // leading spaces before the closer's marker (columns 2/3/4).
    FenceCase {
        name: "indent-bq-mixed-bare",
        doc: "  > ```rust\n  > code\n>```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "indent-bq-mixed-1sp",
        doc: "  > ```rust\n  > code\n> ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "indent-bq-mixed-2sp",
        doc: "  > ```rust\n  > code\n>  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // CRLF equivalent of the tab-item regression.
    FenceCase {
        name: "crlf-tab-item-closer-3sp",
        doc: "- a\n\n\t```rust\r\n\tcode\r\n   ```\r\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    // Hand rows: the same tab-item / indent-bq shapes under their
    // differential names.
    FenceCase {
        name: "hand-tab-open-2sp-close",
        doc: "- a\n\n\t```rust\n\tcode\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "hand-tab-open-3sp-close",
        doc: "- a\n\n\t```rust\n\tcode\n   ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "hand-indent-bq-mixed-1",
        doc: "  > ```rust\n  > code\n>```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "hand-indent-bq-mixed-2",
        doc: "  > ```rust\n  > code\n> ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "hand-indent-bq-mixed-3",
        doc: "  > ```rust\n  > code\n > ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
];

#[test]
fn container_relative_regression_matrix_recloses_all_21_rows() {
    assert_eq!(
        CONTAINER_RELATIVE_REGRESSION_MATRIX.len(),
        21,
        "the reviewer's differential recorded 21 regression rows"
    );
    for case in CONTAINER_RELATIVE_REGRESSION_MATRIX {
        let blocks = codeblocks(case.doc);
        let summary: Vec<(String, bool)> = blocks
            .iter()
            .map(|block| (block.lang.clone(), block.closed))
            .collect();
        let expected: Vec<(String, bool)> = case
            .expected
            .iter()
            .map(|(lang, closed)| (lang.to_string(), *closed))
            .collect();
        assert_eq!(
            summary, expected,
            "{}:\n input: {:?}\n divergence: {:?}",
            case.name, case.doc, case.divergence
        );
    }
}

// ---------------------------------------------------------------------------
// tab-after-marker matrix: pulldown consumes the marker's
// mandatory one-column space and its post indent in the SAME byte-offset
// scan, so a tab immediately after the marker is `4 - (ix - tab_start) % 4`
// columns wide (not a re-based four). Rows verified against live
// pulldown-cmark 0.13.4 — all close.
// ---------------------------------------------------------------------------

const TAB_AFTER_MARKER_MATRIX: &[FenceCase] = &[
    FenceCase {
        name: "tm-bullet-tab-4q",
        doc: "-\ta\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-plus-tab-4q",
        doc: "+\ta\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-ord1-tab-4q",
        doc: "1.\ta\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-ord10-tab-4q",
        doc: "10.\ta\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-sp-5q",
        doc: "-\t a\n\n     ```rust\n     code\n      ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-2sp-4q",
        doc: "-\t  a\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-3sp-4q",
        doc: "-\t   a\n\n    ```rust\n    code\n    ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-2tab-2q",
        doc: "-\t\ta\n\n  ```rust\n  code\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-5closer",
        doc: "-\ta\n\n    ```rust\n    code\n     ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-tab-closer",
        doc: "-\ta\n\n    ```rust\n    code\n\t```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-2q",
        doc: "-\ta\n\n  ```rust\n  code\n  ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-bullet-tab-6closer",
        doc: "-\ta\n\n    ```rust\n    code\n      ```\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-crlf-bullet-tab",
        doc: "-\ta\r\n\r\n    ```rust\r\n    code\r\n    ```\r\n",
        expected: &[("rust", true)],
        divergence: None,
    },
    FenceCase {
        name: "tm-crlf-ord1-tab",
        doc: "1.\ta\r\n\r\n    ```rust\r\n    code\r\n    ```\r\n",
        expected: &[("rust", true)],
        divergence: None,
    },
];

#[test]
fn tab_after_marker_items_match_pulldown() {
    for case in TAB_AFTER_MARKER_MATRIX {
        let blocks = codeblocks(case.doc);
        let summary: Vec<(String, bool)> = blocks
            .iter()
            .map(|block| (block.lang.clone(), block.closed))
            .collect();
        let expected: Vec<(String, bool)> = case
            .expected
            .iter()
            .map(|(lang, closed)| (lang.to_string(), *closed))
            .collect();
        assert_eq!(
            summary, expected,
            "{}:\n input: {:?}\n divergence: {:?}",
            case.name, case.doc, case.divergence
        );
    }
}

#[test]
fn edit_on_tab_after_marker_item_preserves_the_closer() {
    // The item content column is derived with pulldown's true tab
    // arithmetic, so the block scans closed and a content swap never
    // consumes the closing fence (a regression would replace to EOF).
    let doc = "-\ta\n\n    ```rust\n    code\n    ```\n";
    let out = codeblock_edit(doc, 1, None, Some("new\n")).expect("edit");
    assert_eq!(out.text, "-\ta\n\n    ```rust\n    new\n    ```\n");
    let blocks = codeblocks(&out.text);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].closed, "the closing fence must not be consumed");
    assert_eq!(blocks[0].content, "    new\n");
}

// ---------------------------------------------------------------------------
// pulldown's item start is `container_start - outer_indent`
// (bytes minus columns), so the marker window can contain multi-byte
// characters and can land on a non-char boundary — every slice in the
// scanner must walk char boundaries (the scanner must never panic).
// ---------------------------------------------------------------------------

#[test]
fn multi_byte_list_item_content_does_not_panic_the_scanner() {
    let docs = [
        "- ✅ item\n",
        "- ✅ item\n\n    ```rust\n    code\n    ```\n",
        "- é item\n",
        "- 漢 item\n",
        "- a✅b\n",
        "- ✅ COMPLETE: reconciled notes\n",
        "intro\n\n- ✅ done\n\n```rust\ncode\n```\n",
    ];
    for doc in docs {
        let blocks = codeblocks(doc); // must not panic
        let _ = blocks.len();
    }
    let blocks = codeblocks("- ✅ item\n\n    ```rust\n    code\n    ```\n");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].lang, "rust");
    assert!(blocks[0].closed);
    assert_eq!(blocks[0].content, "    code\n");
}

// ---------------------------------------------------------------------------
// Blockquote-fenced blocks: a blockquote's `>` prefix is stripped
// before block parsing per CommonMark §5.1, so a fence inside one is a normal
// closed fence (§4.5) with the container markers excluded from content.
// A close test on the RAW last line would never recognize `> `` ` as a
// closer and would leak the markers into content.
// ---------------------------------------------------------------------------

#[test]
fn blockquoted_fenced_block_scans_as_closed_with_markers_stripped() {
    // The divergence's exact repro.
    let doc = "> ```rust\n> code\n> ```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    let block = &blocks[0];
    assert_eq!(block.lang, "rust");
    assert!(
        block.closed,
        "blockquote-fenced block must be closed (CommonMark §4.5)"
    );
    assert_eq!(
        block.content, "code\n",
        "blockquote `> ` markers excluded from content"
    );
    assert_eq!(
        block.start, 2,
        "start excludes the stripped opening `> ` marker"
    );
    assert_eq!(block.end, 22);
    assert_eq!((block.start_line, block.end_line), (1, 3));
}

#[test]
fn nested_blockquote_fence_strips_every_marker_level() {
    // Two blockquote containers: `> > ` per line, both stripped so the inner
    // fenced block sees only `code line`.
    let doc = "> > ```rust\n> > code line\n> > ```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    let block = &blocks[0];
    assert_eq!(block.lang, "rust");
    assert!(block.closed);
    assert_eq!(
        block.content, "code line\n",
        "every blockquote marker level stripped from content"
    );
    assert_eq!((block.start_line, block.end_line), (1, 3));
}

#[test]
fn blockquote_fence_marker_variants_scan_closed() {
    // `>` with no following space, `>` + tab marker, tilde fences, adjacent
    // `>>` nesting, and content that begins with a marker one level deeper
    // than the container (which must be kept as literal code).
    let cases: &[(&str, &str)] = &[
        ("> ```rust\n> code\n> ```\n", "code\n"),
        (">```rust\n>code\n>```\n", "code\n"),
        (">\t```rust\n>\tcode\n>\t```\n", "code\n"),
        ("> ~~~rust\n> code\n> ~~~\n", "code\n"),
        (">> ```rust\n>> code\n>> ```\n", "code\n"),
        ("> > ```rust\n> > code\n> > ```\n", "code\n"),
        ("> ```rust\n> > git log\n> ```\n", "> git log\n"),
    ];
    for (doc, content) in cases {
        let blocks = codeblocks(doc);
        assert_eq!(blocks.len(), 1, "one block for {doc:?}");
        assert_eq!(blocks[0].lang, "rust", "lang for {doc:?}");
        assert!(blocks[0].closed, "closed for {doc:?}");
        assert_eq!(blocks[0].content, *content, "content for {doc:?}");
    }
}

#[test]
fn blockquote_fence_inside_list_item_scans_closed() {
    // The list-item indentation stays (the scanner's pinned verbatim-indent
    // convention for list fences); the blockquote `>` marker is stripped.
    let doc = "- item\n\n  > ```rust\n  > code\n  > ```\n";
    let blocks = codeblocks(doc);
    assert_eq!(blocks.len(), 1);
    let block = &blocks[0];
    assert_eq!(block.lang, "rust");
    assert!(block.closed);
    assert_eq!(
        block.content, "  code\n",
        "list indent kept, blockquote marker stripped"
    );
    assert_eq!((block.start_line, block.end_line), (3, 5));
}

#[test]
fn codeblock_edit_preserves_blockquote_fence_container() {
    // A lang-only edit of a blockquote-fenced block keeps the `> ` markers
    // on both fence lines, so the block stays closed and inside the quote;
    // a no-op edit stays byte-identical.
    let doc = "> ```rust\n> code\n> ```\n";
    let changed = codeblock_edit(doc, 1, Some("python"), None).expect("lang edit");
    assert_eq!(changed.text, "> ```python\n> code\n> ```\n");
    let reparsed = codeblocks(&changed.text);
    assert_eq!(reparsed.len(), 1);
    assert_eq!(reparsed[0].lang, "python");
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "code\n");

    let noop = codeblock_edit(doc, 1, Some("rust"), None).expect("noop");
    assert!(!noop.changed);
    assert_eq!(noop.text, doc);
}

// ---------------------------------------------------------------------------
// Container-aware write ops: the scanner strips
// blockquote `>` markers, so the write ops must re-prefix every
// emitted line with the target block's container prefix, keep the block
// inside its quote, and never leave an orphan marker line behind. The
// caller supplies the marker-stripped INNER content (what `codeblocks`
// reports); the op round-trips it byte-stably when nothing changes and,
// on a real change, re-prefixes so the block stays closed inside the quote.
// ---------------------------------------------------------------------------

#[test]
fn codeblock_edit_preserves_blockquote_markers_on_content_swap() {
    // Writing the reported (marker-stripped) content back is a semantic
    // no-op (round-trip byte-stable); a real content swap re-prefixes every
    // line so the block stays inside the quote.
    let doc = "> ```rust\n> code\n> ```\n";
    let noop = codeblock_edit(doc, 1, None, Some("code\n")).expect("semantic no-op");
    assert!(
        !noop.changed,
        "writing the reported content back is a no-op"
    );
    assert_eq!(
        noop.text, doc,
        "round-trip byte-stable when nothing changes"
    );

    let changed = codeblock_edit(doc, 1, None, Some("fn main() {}\n")).expect("content edit");
    assert_eq!(changed.text, "> ```rust\n> fn main() {}\n> ```\n");
    let reparsed = codeblocks(&changed.text);
    assert_eq!(reparsed.len(), 1);
    assert_eq!(reparsed[0].lang, "rust");
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "fn main() {}\n");

    let changed = codeblock_edit(doc, 1, Some("python"), Some("x = 1\n")).expect("lang+content");
    assert_eq!(changed.text, "> ```python\n> x = 1\n> ```\n");
    assert!(codeblocks(&changed.text)[0].closed);
}

#[test]
fn codeblock_add_before_blockquote_fence_stays_in_container() {
    // Add before: inserting before a blockquote-fenced block must emit a
    // fully blockquote-prefixed block (every emitted line keeps the `> `
    // container marker) and leave the target as a discrete block — never a
    // raw unwrapped block whose content escapes the container.
    let doc = "intro\n\n> ```rust\n> code\n> ```\n\noutro\n";
    let out = codeblock_add(doc, Some(1), Some("sh"), "x\n").expect("add before blockquote");
    assert_eq!(
        out.text,
        "intro\n\n> ```sh\n> x\n> ```\n> ```rust\n> code\n> ```\n\noutro\n"
    );
    let reparsed = codeblocks(&out.text);
    assert_eq!(reparsed.len(), 2, "target survives as a discrete block");
    assert_eq!(reparsed[0].lang, "sh");
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "x\n");
    assert_eq!(reparsed[1].lang, "rust");
    assert!(reparsed[1].closed);
    assert_eq!(reparsed[1].content, "code\n");
}

#[test]
fn codeblock_remove_blockquote_fence_leaves_no_orphan_marker() {
    // Removing a blockquote-fenced block must consume the opening line's
    // `> ` marker span so no orphan bare `>` line survives, and the
    // junction normalizes like any other remove.
    let doc = "> ```rust\n> code\n> ```\ntext\n";
    let out = codeblock_remove(doc, 1).expect("remove blockquote block");
    assert_eq!(out.text, "text\n", "no orphan bare `>` marker line");

    let doc = "intro\n\n> ```rust\n> code\n> ```\n\noutro\n";
    let out = codeblock_remove(doc, 1).expect("remove mid-doc blockquote block");
    assert_eq!(out.text, "intro\n\noutro\n");
}

#[test]
fn ops_are_container_aware_at_nested_blockquote_depth() {
    // Both marker levels are re-prefixed on a nested blockquote target.
    let doc = "> > ```rust\n> > code\n> > ```\n";
    let out = codeblock_edit(doc, 1, Some("python"), Some("x\n")).expect("edit nested");
    assert_eq!(out.text, "> > ```python\n> > x\n> > ```\n");
    let reparsed = codeblocks(&out.text);
    assert_eq!(reparsed.len(), 1);
    assert_eq!(reparsed[0].lang, "python");
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "x\n");

    let out = codeblock_remove(doc, 1).expect("remove nested");
    assert_eq!(out.text, "");
}

// ---------------------------------------------------------------------------
// List-item-indented write ops: the container-prefix machinery is
// generalised from blockquote targets to ANY non-empty opener prefix, so
// list-item-indented fences (`  ```rust` inside an item) get the same
// treatment. Canonical form:
//   - The scanner reports list-item content verbatim, padding included
//     (`"  code\n"`), per the list-fence convention.
//   - The ops treat caller-supplied content as the item's INNER text
//     (bare): a content swap is re-prefixed with the item's raw padding
//     column (`"  "`), so the written line carries `"  code2\n"` and the
//     block stays inside the item.
//   - Supplying the reported padded value is a byte-stable no-op; a real
//     change should be supplied bare (the padding is re-applied).
// CRLF: the opening fence line's original line ending is preserved on real
// edits (no half-LF normalization of a CRLF block).
// ---------------------------------------------------------------------------

#[test]
fn codeblock_add_before_list_indented_fence_stays_in_item() {
    // Add before: inserting before a list-item-indented fence must emit a
    // fully padded block and leave the target as a discrete closed block
    // inside the same item.
    let doc = "- item\n\n  ```rust\n  code\n  ```\n";
    let out = codeblock_add(doc, Some(1), Some("sh"), "x\n").expect("add before list fence");
    assert_eq!(
        out.text,
        "- item\n\n  ```sh\n  x\n  ```\n  ```rust\n  code\n  ```\n"
    );
    let reparsed = codeblocks(&out.text);
    assert_eq!(reparsed.len(), 2, "target survives as a discrete block");
    assert_eq!(reparsed[0].lang, "sh");
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "  x\n");
    assert_eq!(reparsed[1].lang, "rust");
    assert!(reparsed[1].closed);
    assert_eq!(reparsed[1].content, "  code\n");
}

#[test]
fn codeblock_edit_list_indented_fence_keeps_item_padding() {
    // Edit: a content swap is re-prefixed with the item's padding column
    // so the block stays inside the item and closed; the reported padded
    // value round-trips byte-stably.
    let doc = "- item\n\n  ```rust\n  code\n  ```\n";
    let noop = codeblock_edit(doc, 1, None, Some("  code\n")).expect("semantic no-op");
    assert!(
        !noop.changed,
        "writing the reported padded value back is a no-op"
    );
    assert_eq!(noop.text, doc, "round-trip byte-stable");

    let changed = codeblock_edit(doc, 1, None, Some("code2\n")).expect("content swap");
    assert_eq!(changed.text, "- item\n\n  ```rust\n  code2\n  ```\n");
    let reparsed = codeblocks(&changed.text);
    assert_eq!(reparsed.len(), 1);
    assert_eq!(reparsed[0].lang, "rust");
    assert!(reparsed[0].closed);
    assert_eq!(
        reparsed[0].content, "  code2\n",
        "item padding column preserved"
    );
}

#[test]
fn codeblock_remove_list_indented_fence_leaves_no_orphan_padding() {
    // Remove: consuming from the opener line start removes the item padding
    // too — no orphan bare-indent line survives.
    let doc = "- item\n\n  ```rust\n  code\n  ```\ntext\n\n";
    let out = codeblock_remove(doc, 1).expect("remove list-indented block");
    assert_eq!(
        out.text, "- item\n\ntext\n\n",
        "no orphan `  ` padding line"
    );
}

#[test]
fn codeblock_ops_container_aware_recombinations_and_plain_pivot() {
    // Recombinations + plain pivot: list+blockquote keeps the blockquote
    // behaviour; plain column-0 fences stay byte-identical.
    let list_quote = "- item\n\n  > ```rust\n  > code\n  > ```\n";
    let changed = codeblock_edit(list_quote, 1, None, Some("new\n")).expect("list+quote swap");
    assert_eq!(changed.text, "- item\n\n  > ```rust\n  > new\n  > ```\n");
    let reparsed = codeblocks(&changed.text);
    assert_eq!(reparsed.len(), 1);
    assert!(reparsed[0].closed);
    assert_eq!(
        reparsed[0].content, "  new\n",
        "quote marker stripped, list padding kept"
    );

    // Plain target: bare add-before/edit/remove stays byte-identical.
    let plain = "```rust\ncode\n```\ntail\n";
    let out = codeblock_add(plain, Some(1), Some("sh"), "x\n").expect("plain add");
    assert_eq!(out.text, "```sh\nx\n```\n```rust\ncode\n```\ntail\n");

    // Deep 2-level item (>= 4-space padding): the scanner closes it, so the
    // op plays the closed contract — a real content swap re-pads the new
    // line and never consumes the closing fence into replaced content.
    let deep = "- a\n  - b\n\n    ```rust\n    code\n    ```\n";
    let blocks = codeblocks(deep);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].closed, "deep-list fence scans closed");
    assert_eq!(blocks[0].content, "    code\n", "padding kept verbatim");

    let out = codeblock_edit(deep, 1, None, Some("new\n")).expect("deep edit");
    assert_eq!(out.text, "- a\n  - b\n\n    ```rust\n    new\n    ```\n");
    let reparsed = codeblocks(&out.text);
    assert_eq!(reparsed.len(), 1);
    assert!(reparsed[0].closed, "deep edit stays closed");
    assert_eq!(reparsed[0].content, "    new\n");
}

// ---------------------------------------------------------------------------
// The ADD/EDIT content guard is column-aware against the target fence's
// opener column: a caller-supplied line that, once re-prefixed into the
// container, would carry a fence at column `[opener_column, opener_column
// + 3]` is rejected — including tab-led lines, where a `\t` after the
// container prefix can land inside the band even though a space-equivalent
// line is rejected. Lines outside the band (e.g. a tab that expands past
// `opener + 3`) are content and must stay allowed.
// ---------------------------------------------------------------------------

#[test]
fn edit_rejects_tab_led_closer_inside_container_content() {
    let doc = "- item\n\n  ```rust\n  code\n  ```\n";
    // Emitted `  \t``` ` → fence column 4; opener column 2; band [2, 5].
    let err = codeblock_edit(doc, 1, None, Some("x\n\t```\n")).expect_err("tab-led closer");
    assert_eq!(
        err,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 4 }
    );
}

#[test]
fn add_before_container_rejects_tab_led_closer_in_content() {
    let doc = "intro\n\n> ```rust\n> code\n> ```\n\noutro\n";
    // New block is emitted with the `> ` prefix; the caller line `\t``` `
    // becomes `> \t``` ` → fence column 4; opener column 2; band [2, 5].
    let err = codeblock_add(doc, Some(1), Some("sh"), "x\n\t```\n").expect_err("tab-led closer");
    assert_eq!(
        err,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 4 }
    );
}

#[test]
fn guard_rejection_names_the_content_line_and_fence_column() {
    // Top-level space closer: column 3; the loud message names it.
    let top = codeblock_add("", None, Some("rust"), "x\n   ```\n").expect_err("spaced closer");
    assert_eq!(
        top,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 3 }
    );
    assert!(
        top.to_string().contains("column 3"),
        "message names the column: {top}"
    );

    // Blockquote + tab-led line: emitted `> \t``` ` → column 4, band [2, 5]
    // (tab stop measured from the raw line start, marker included).
    let bq = "> ```rust\n> code\n> ```\n";
    let quoted = codeblock_edit(bq, 1, None, Some("x\n\t```\n")).expect_err("bq tab closer");
    assert_eq!(
        quoted,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 4 }
    );
}

#[test]
fn guard_allows_top_level_tab_content_and_rejects_by_column_band() {
    // Top level: a tab-led content line lands at column 4 — outside the
    // [0, 3] band — so it is content, not a closer.
    let added = codeblock_add("", None, Some("rust"), "x\n\t```\n").expect("top-level tab content");
    let blocks = codeblocks(&added.text);
    assert_eq!(blocks.len(), 1);
    assert!(
        blocks[0].closed,
        "the block's own closer ends it, not the tab-led content line"
    );
    assert_eq!(blocks[0].content, "x\n\t```\n");

    // w = 2 item: opener column 2, band [2, 5]. Raw 0/1/2-space lines land
    // at columns 2/3/4 and a tab-led line lands at column 4 — all rejected.
    let doc = "- item\n\n  ```rust\n  code\n  ```\n";
    for content in ["x\n```\n", "x\n ```\n", "x\n  ```\n", "x\n\t```\n"] {
        assert!(
            matches!(
                codeblock_edit(doc, 1, None, Some(content)),
                Err(CodeBlockError::ClosingFenceInContent { .. })
            ),
            "band line must be rejected: {content:?}"
        );
    }
    // A raw 4-space line lands at column 6 (opener + 4) — outside the band.
    let out = codeblock_edit(doc, 1, None, Some("x\n    ```\n")).expect("column 6 is content");
    assert_eq!(out.text, "- item\n\n  ```rust\n  x\n      ```\n  ```\n");
    let reparsed = codeblocks(&out.text);
    assert_eq!(reparsed.len(), 1);
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "  x\n      ```\n");
}

#[test]
fn guard_distance_legs_use_the_target_container() {
    // w = 4 item (container strip point at column 4): the chain consumes
    // four columns and the line's own indentation decides.
    let deep = "- a\n  - b\n\n    ```rust\n    code\n    ```\n";
    // Raw 1-space line → emitted `     ``` ` → one column past the strip
    // point → closer → rejected.
    assert_eq!(
        codeblock_edit(deep, 1, None, Some("x\n ```\n")),
        Err(CodeBlockError::ClosingFenceInContent { line: 2, column: 5 }),
        "one column past the container strip point"
    );
    // Raw tab → emitted `    \t``` ` → the tab reaches the next stop four
    // columns past the strip point → content → allowed.
    let out = codeblock_edit(deep, 1, None, Some("x\n\t```\n")).expect("four columns is content");
    assert_eq!(
        out.text,
        "- a\n  - b\n\n    ```rust\n    x\n    \t```\n    ```\n"
    );
    let reparsed = codeblocks(&out.text);
    assert_eq!(reparsed.len(), 1);
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "    x\n    \t```\n");

    // Blockquote target (prefix `> `): the tab-led line `> \t``` ` puts the
    // fence four columns past the quote's strip point → rejected.
    let bq = "> ```rust\n> code\n> ```\n";
    let err = codeblock_edit(bq, 1, None, Some("\t```\n")).expect_err("bq tab-led closer");
    assert_eq!(
        err,
        CodeBlockError::ClosingFenceInContent { line: 1, column: 4 }
    );
}

#[test]
fn guard_allows_tab_marker_remainder_content_in_tab_quote() {
    // A `>\t` quote consumes one column of its tab as the marker's
    // optional space and carries the two-column remainder into the closer's
    // indentation. A `>\t` prefix plus a 2-space caller line
    // therefore reaches four columns past the quote's strip point →
    // pulldown treats it as CONTENT, so the guard must allow it; one space
    // (three columns) still closes.
    let doc = ">\t```rust\n>\tcode\n>\t```\n";
    let allowed =
        codeblock_edit(doc, 1, None, Some("x\n  ```\n")).expect("2-space remainder is content");
    assert_eq!(allowed.text, ">\t```rust\n>\tx\n>\t  ```\n>\t```\n");
    let reparsed = codeblocks(&allowed.text);
    assert_eq!(reparsed.len(), 1);
    assert!(reparsed[0].closed);
    assert_eq!(reparsed[0].content, "x\n  ```\n");

    let allowed3 =
        codeblock_edit(doc, 1, None, Some("x\n   ```\n")).expect("3-space remainder is content");
    assert_eq!(allowed3.text, ">\t```rust\n>\tx\n>\t   ```\n>\t```\n");
    assert!(codeblocks(&allowed3.text)[0].closed);

    // One space after the prefix lands at three columns → a real closer.
    let err = codeblock_edit(doc, 1, None, Some("x\n ```\n")).expect_err("1-space closer");
    assert_eq!(
        err,
        CodeBlockError::ClosingFenceInContent { line: 2, column: 5 }
    );
}

#[test]
fn codeblock_edit_preserves_crlf_opening_fence() {
    // CRLF: a real edit of a CRLF-fenced block must not half-normalize the
    // opening fence line to LF; blockquote `\r` handling stays verbatim per
    // the module contract.
    let doc = "> ```rust\r\n> code\r\n> ```\r\n";
    let changed = codeblock_edit(doc, 1, None, Some("code2\n")).expect("CRLF swap");
    assert_eq!(
        changed.text, "> ```rust\r\n> code2\n> ```\r\n",
        "opening fence keeps CRLF"
    );

    let lang = codeblock_edit(doc, 1, Some("python"), None).expect("CRLF lang-only");
    assert_eq!(lang.text, "> ```python\r\n> code\r\n> ```\r\n");
}

#[test]
fn plain_fences_without_blockquotes_scan_byte_identically() {
    // Regression pivots: plain fence, tilde fence, info string, and
    // unterminated fence must keep their exact behaviour.
    let doc = "```rust\nfn main() {}\n```\n\n~~~yaml\nk: v\n~~~\n\n```python\nprint(1)\n```\n\ntext\n\n```bash\necho hi\n";
    let blocks = codeblocks(doc);
    let summary: Vec<(&str, bool, &str)> = blocks
        .iter()
        .map(|b| (b.lang.as_str(), b.closed, b.content.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("rust", true, "fn main() {}\n"),
            ("yaml", true, "k: v\n"),
            ("python", true, "print(1)\n"),
            ("bash", false, "echo hi\n"),
        ]
    );
    // Byte offsets and line numbers of a plain fence stay identical.
    let plain = codeblocks("```rust\ncode\n```\n");
    assert_eq!(
        (
            plain[0].start,
            plain[0].end,
            plain[0].start_line,
            plain[0].end_line
        ),
        (0, 16, 1, 3)
    );
}

/// The stability oracle: code-block inventory must be identical
/// before and after a serialize round-trip (`Document::parse` →
/// `to_markdown`). The scanner feeds edit ops AND graph extraction, so an
/// inventory drift on an unchanged document would silently corrupt both.
#[test]
fn codeblock_inventory_stable_across_roundtrip() {
    let fixtures = [
        "> ```rust\n> code\n> ```\n",
        "- item\n\n  ```rust\n  code\n  ```\n",
        "````rust\na ```inner``` b\n````\n",
        "```rust\ncode\n```\n\ntext\n\n```\n",
        "```ru`st\ncode\n```\n",
        "---\ntitle: T\n---\n\n# T\n\n```rust\na\n```\n```python\nb\n```\n",
    ];
    for doc in fixtures {
        let before = codeblocks(doc);
        let parsed = Document::parse(doc).expect("fixture parses");
        let after = codeblocks(&parsed.to_markdown());
        let summarize =
            |blocks: &[nask_core::codeblock::CodeBlock]| -> Vec<(String, bool, String)> {
                blocks
                    .iter()
                    .map(|b| (b.lang.clone(), b.closed, b.content.clone()))
                    .collect()
            };
        assert_eq!(
            summarize(&after),
            summarize(&before),
            "inventory drift in fixture {doc:?}"
        );
    }
}

proptest! {
    /// Inventory-stability property: for document bodies built
    /// out of fenced blocks with arbitrary languages and content, the
    /// scanner's block inventory is identical before/after the serialize
    /// round-trip. This is the generator-wide version of the fixture test
    /// above.
    #[test]
    fn prop_codeblock_inventory_stable(
        langs in prop::collection::vec(
            prop::sample::select(&["rust", "python", "", "text", "yaml"][..])
                .prop_map(str::to_string),
            0..6,
        ),
        line_counts in prop::collection::vec(0usize..6, 0..6),
    ) {
        let mut doc = String::new();
        for (lang, count) in langs.iter().zip(line_counts.iter()) {
            doc.push_str("```");
            doc.push_str(lang);
            doc.push('\n');
            for _ in 0..*count {
                doc.push_str("line\n");
            }
            doc.push_str("```\n");
        }
        let before = codeblocks(&doc);
        let parsed = Document::parse(&doc).expect("generated doc parses");
        let after = codeblocks(&parsed.to_markdown());
        prop_assert_eq!(
            after.len(),
            before.len(),
            "block count drift on {:?}",
            doc
        );
        for (b, a) in before.iter().zip(after.iter()) {
            prop_assert_eq!(a.closed, b.closed, "closed drift on {:?}", doc);
            prop_assert_eq!(&a.lang, &b.lang, "lang drift on {:?}", doc);
            prop_assert_eq!(&a.content, &b.content, "content drift on {:?}", doc);
        }
    }
}
