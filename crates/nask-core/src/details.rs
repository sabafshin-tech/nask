// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Collapsible `<details>`-block editing: extraction, add, edit, remove.
//!
//! Details blocks are the standard GFM-compatible collapsible-section
//! mechanism — raw HTML `<details>` / `<summary>` / `</details>` — which
//! GitHub, GitLab, Obsidian and mdbook all render collapsed by default.
//! Docs are edited through four pure functions over a document string —
//! [`details_blocks`] (read), [`details_add`], [`details_edit`] and
//! [`details_remove`] (write) — so both the CLI and the MCP server share
//! one implementation.
//!
//! # Block model (decisions)
//!
//! - A **details block** is a top-level `<details>` … `</details>` pair.
//!   Nested details are *content* of their outer block: list/add/edit/
//!   remove address top-level blocks only (1-based indices), and a
//!   nested pair keeps its outer block from closing.
//! - Tag lines are detected with any leading whitespace and
//!   **case-insensitively** (`<DETAILS>` is valid HTML). Lines inside
//!   fenced code blocks (via [`crate::codeblock::codeblocks`]) are never
//!   tag lines — a `<details>` inside a fenced `html` sample block is
//!   not a block.
//! - A block's **summary** is the first `<summary>` element at depth 1
//!   (immediately inside the block, before any nested details). The
//!   summary text spans from the `<summary>` tag to the `</summary>`
//!   tag (possibly across lines); an unclosed `</summary>` makes the
//!   summary swallow the block's content (lint flags it). The summary
//!   may share the `<details>` opening line —
//!   `<details><summary>…</summary>` is the one-line form in GitHub's
//!   own docs — and a trailing `</summary>` may sit on the
//!   `</details>` line; same-line tags count as the block's first
//!   `<summary>` at depth 1.
//! - The **content** region is line-granular: it runs from the end of
//!   the summary's line (or of the `<details>` opening line when the
//!   block has no summary) to the start of the `</details>` line. A
//!   summary and content on the same line are a writer's choice: the
//!   trailing text stays on the summary line, outside the content
//!   region.
//!
//! # Canonical render (add)
//!
//! ```markdown
//! <details>
//! <summary>Summary</summary>
//!
//! Content here.
//! </details>
//! ```
//!
//! The blank line after `</summary>` is required for GitHub's markdown
//! rendering inside the block; `details_add` always writes it (an empty
//! content is rendered without it). A non-empty summary is mandatory on
//! add — the missing-summary lint warning is a convention the tool
//! never writes itself.
//!
//! # Source preservation
//!
//! Add/edit/remove only touch the target block: everything else is
//! byte-identical. Edits replace the summary region and/or the content
//! region in place; an edit whose summary and content both match the
//! block's current state is a no-op that returns the input unchanged.
//! Content is *logical*: the region's leading blank separator line
//! (required after `</summary>` for GitHub's rendering) is a property
//! of the block — a content edit compares against the region with that
//! separator stripped and restores it on write, so re-passing the
//! block's logical content is byte-identical and a content edit never
//! deletes the separator (empty content renders without it, matching
//! `details_add`). An empty-string summary on edit *removes* the
//! summary (its line's newline stays, so the first content line starts
//! fresh).
//!
//! # Block-closing content is rejected (design decision)
//!
//! Content whose lines would close the *outer* block — a `</details>`
//! line that drops the nesting depth below 1 (balanced nested
//! `<details>` pairs in the content are fine) — is rejected with
//! [`DetailsError::ClosingTagInContent`] naming the content line, so an
//! add/edit can never silently truncate the block. This mirrors the
//! codeblock ops' fence-closing rejection.
//!
//! # Removal
//!
//! [`details_remove`] deletes the block and its trailing blank line,
//! then normalizes the junction so the neighbors never merge into one
//! paragraph: a single blank line is restored between them when neither
//! side already provides one.

use crate::codeblock::codeblocks;
use thiserror::Error;

/// One details block, in document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailsBlock {
    /// 1-based index in document order (top-level blocks only).
    pub index: usize,
    /// The summary text (between `<summary>` and `</summary>`), trimmed.
    /// Empty when the block has no summary.
    pub summary: String,
    /// Whether the block has a `<summary>` tag at depth 1.
    pub has_summary: bool,
    /// Whether the summary's `</summary>` tag is present.
    pub summary_closed: bool,
    /// Byte offset of the `<summary>` tag, `0` when the block has none.
    pub summary_tag_start: usize,
    /// Byte offset just past the `</summary>` tag, `0` when the block
    /// has none or the summary is unclosed.
    pub summary_tag_end: usize,
    /// Raw bytes of the content region (line-granular; see the module
    /// docs). Empty when the block has none.
    pub content: String,
    /// Byte offset where the content region starts.
    pub content_start: usize,
    /// Byte offset where the content region ends (the start of the
    /// `</details>` line, or the end of the document for an unterminated
    /// block).
    pub content_end: usize,
    /// 1-based document line of the `<details>` tag.
    pub start_line: usize,
    /// 1-based document line of the `</details>` tag — or of the last
    /// line when the block is unterminated.
    pub end_line: usize,
    /// 1-based document line of the summary's `<summary>` tag, `0` when
    /// the block has no summary.
    pub summary_line: usize,
    /// Byte offset of the `<details>` tag's first character.
    pub start: usize,
    /// Byte offset just past the `</details>` line (its newline
    /// included) — or the end of the document for an unterminated block.
    pub end: usize,
    /// Whether the block has a closing `</details>` tag. `false` =
    /// unterminated: the block runs to the end of the document.
    pub closed: bool,
}

/// The full details scan of a document: blocks plus stray closing tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailsScan {
    /// The top-level details blocks, in document order.
    pub blocks: Vec<DetailsBlock>,
    /// 1-based lines of `</details>` tags with no matching open. These
    /// are not blocks — lint reports them so hand-edits surface.
    pub stray_closes: Vec<usize>,
}

/// The outcome of a details write op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailsChange {
    /// The full mutated document text.
    pub text: String,
    /// 1-based index of the affected block (for `add`: the new block's
    /// position).
    pub index: usize,
    /// The block's summary after the op (for `remove`: the removed
    /// block's summary).
    pub summary: String,
    /// Whether the document actually changed. `false` = the input was
    /// returned byte-identical (a no-op edit).
    pub changed: bool,
}

/// Errors from the details ops.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DetailsError {
    /// The block index addressed a block that does not exist. `count` is
    /// the number of top-level blocks in the document.
    #[error("details block index {index} out of range (have {count})")]
    IndexOutOfRange {
        /// The invalid 1-based index.
        index: usize,
        /// Number of top-level blocks in the document.
        count: usize,
    },
    /// The summary is empty (add only — a details block needs a
    /// summary; use edit with an empty string to remove one).
    #[error("summary must not be empty")]
    EmptySummary,
    /// The summary contains a newline (summaries are single-line).
    #[error("summary must be a single line")]
    SummaryMultiline,
    /// A content line would close the outer block (see the module docs
    /// for the exact condition).
    #[error("content line {line} would close the details block")]
    ClosingTagInContent {
        /// 1-based line number within the content (not the document).
        line: usize,
    },
    /// The block wraps a Nask-managed section tail (`## History` /
    /// `## Comments` folded as `<details>`). Editing or
    /// removing it would destroy the history log / comment thread or
    /// break the folded-tail contract; the dedicated tools are the only
    /// mutation path.
    #[error(
        "cannot modify details block {index}: it wraps the tool-managed `{section}` section \
         (use the dedicated nask {tool} tools instead)"
    )]
    ProtectedTail {
        /// The 1-based block index the caller addressed.
        index: usize,
        /// The wrapped section name (`History` / `Comments`).
        section: &'static str,
        /// The dedicated tool pointer (`history` / `comment`).
        tool: &'static str,
    },
}

/// One document line: byte range.
struct Line {
    /// Byte offset of the line start.
    start: usize,
    /// Byte offset just past the line (its `\n` included; `text.len()`
    /// for the last line).
    end: usize,
}

/// The scanner state of the open block.
#[derive(Debug, Default)]
struct OpenBlock {
    /// 1-based index (top-level blocks so far + 1).
    index: usize,
    /// Byte offset of the `<details>` tag.
    start: usize,
    /// 1-based line of the `<details>` tag.
    start_line: usize,
    /// 1-based line of the last scanned line inside the block.
    end_line: usize,
    /// Byte offset of the `<summary>` tag, `None` until seen.
    summary_tag_start: Option<usize>,
    /// Byte offset just past the `</summary>` tag, `None` until seen.
    summary_tag_end: Option<usize>,
    /// 1-based line of the `<summary>` tag.
    summary_line: usize,
    /// Byte offset where the content region starts (updated when the
    /// summary closes).
    content_start: usize,
}

/// Whether `line` opens a details block (`<details>` or `<details ...`,
/// any indent, case-insensitive).
fn is_open_tag(line: &str) -> bool {
    let line = line.trim_start().to_ascii_lowercase();
    line.starts_with("<details>") || line.starts_with("<details ")
}

/// Whether `line` closes a details block (`</details>`, any indent,
/// case-insensitive).
fn is_close_tag(line: &str) -> bool {
    line.trim_start()
        .to_ascii_lowercase()
        .starts_with("</details>")
}

/// Return the first inline closing tag in `line`, case-insensitively.
fn close_tag_offset(line: &str) -> Option<usize> {
    tag_offset(line, "</details>")
}

/// The byte offset of the first occurrence of `tag` in `line`
/// (case-insensitive), or `None`.
fn tag_offset(line: &str, tag: &str) -> Option<usize> {
    line.to_ascii_lowercase().find(&tag.to_ascii_lowercase())
}

/// Scan `line` for the block's summary tags: the first `<summary>` at
/// depth 1 — the `<details>` opening line counts (GitHub's documented
/// one-line form) — and its `</summary>` closer. When the block
/// already has its opener, only the closer is looked for; a closer
/// must follow its opener (a stray `</summary>` before `<summary>` on
/// the same line is not one). `content_start` moves past the line only
/// when `update_content` is set — the `</details>`-line scan must not
/// push it past the block's end.
fn scan_summary(
    state: &mut OpenBlock,
    line_start: usize,
    line: &str,
    line_no: usize,
    update_content: bool,
) {
    let line_end = line_start + line.len();
    if state.summary_tag_start.is_none()
        && let Some(at) = tag_offset(line, "<summary>")
    {
        state.summary_tag_start = Some(line_start + at);
        state.summary_line = line_no;
        if update_content {
            state.content_start = line_end;
        }
        // The closer may share the line, but only after the opener.
        let rest = &line[at + "<summary>".len()..];
        if let Some(at2) = tag_offset(rest, "</summary>") {
            let summary_end = line_start + at + "<summary>".len() + at2 + "</summary>".len();
            state.summary_tag_end = Some(summary_end);
            if update_content {
                let trailing = &line[at + "<summary>".len() + at2 + "</summary>".len()..];
                state.content_start = if trailing.trim().is_empty() {
                    line_end
                } else {
                    summary_end
                };
            }
        }
        return;
    }
    if state.summary_tag_start.is_some()
        && state.summary_tag_end.is_none()
        && let Some(at) = tag_offset(line, "</summary>")
    {
        state.summary_tag_end = Some(line_start + at + "</summary>".len());
        if update_content {
            state.content_start = line_end;
        }
    }
}

/// The first content line (1-based) that would close the outer block,
/// if any: lines are scanned with the depth starting at 1 (inside the
/// outer block); a `</details>` line that drops the depth to 0 closes
/// it. Balanced nested `<details>` pairs inside the content keep the
/// depth above 0.
fn closing_line_in_content(content: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (i, line) in content.lines().enumerate() {
        if is_open_tag(line) {
            depth += 1;
        } else if is_close_tag(line) {
            if depth == 1 {
                return Some(i + 1);
            }
            depth -= 1;
        }
    }
    None
}

/// The block's summary text, computed at finalization: the bytes
/// between the `<summary>` and `</summary>` tags, trimmed — or, when
/// the summary is unclosed, everything after the `<summary>` tag up to
/// the block's end (the summary swallows the content; lint flags it).
fn summarize(doc: &str, state: &OpenBlock, content_end: usize) -> (String, bool, bool) {
    let Some(tag_start) = state.summary_tag_start else {
        return (String::new(), false, false);
    };
    let Some(tag_end) = state.summary_tag_end else {
        let after_tag = tag_start + "<summary>".len();
        return (doc[after_tag..content_end].trim().to_string(), true, false);
    };
    let after_tag = tag_start + "<summary>".len();
    // `tag_end` sits just past the `</summary>` tag; the summary text
    // ends where the tag starts.
    let text_end = tag_end - "</summary>".len();
    (doc[after_tag..text_end].trim().to_string(), true, true)
}

/// Finalize an open block into a [`DetailsBlock`] with the given end
/// line, content end, and closed state.
fn finalize(
    doc: &str,
    state: &OpenBlock,
    end_line: usize,
    content_end: usize,
    end: usize,
    closed: bool,
) -> DetailsBlock {
    let (summary, has_summary, summary_closed) = summarize(doc, state, content_end);
    DetailsBlock {
        index: state.index,
        summary,
        has_summary,
        summary_closed,
        summary_tag_start: state.summary_tag_start.unwrap_or(0),
        summary_tag_end: state.summary_tag_end.unwrap_or(0),
        content: doc[state.content_start..content_end].to_string(),
        content_start: state.content_start,
        content_end,
        start_line: state.start_line,
        end_line,
        summary_line: state.summary_line,
        start: state.start,
        end,
        closed,
    }
}

/// List the top-level details blocks of a document, in document order,
/// plus the stray `</details>` lines. Fenced code-block lines are never
/// tag lines; an unterminated block is reported as open (`closed:
/// false`) running to the end of the document.
#[must_use]
pub fn details_blocks(doc: &str) -> DetailsScan {
    // The ONE line-model splitter, adapted into this
    // module's `Line` view.
    let lines: Vec<Line> = crate::line_edit::byte_ranges(doc)
        .into_iter()
        .map(|(start, end)| Line { start, end })
        .collect();
    let code_ranges: Vec<(usize, usize)> = codeblocks(doc)
        .into_iter()
        .map(|block| (block.start, block.end))
        .collect();
    let mut blocks = Vec::new();
    let mut stray_closes = Vec::new();
    let mut depth = 0usize;
    let mut open: Option<OpenBlock> = None;
    for (i, line) in lines.iter().enumerate() {
        let text = &doc[line.start..line.end];
        let in_code = code_ranges
            .iter()
            .any(|(start, end)| *start <= line.start && line.start < *end);
        let text = if in_code { "" } else { text };
        if is_open_tag(text) {
            depth += 1;
            if depth == 1 {
                open = Some(OpenBlock {
                    index: blocks.len() + 1,
                    start: line.start,
                    start_line: i + 1,
                    end_line: i + 1,
                    content_start: text.find('>').map_or(line.end, |at| {
                        let after_open = &text[at + 1..];
                        if after_open.trim().is_empty() {
                            line.end
                        } else {
                            line.start + at + 1
                        }
                    }),
                    ..OpenBlock::default()
                });
                // The opening line may carry the block's summary — the
                // one-line form `<details><summary>…</summary>` (the
                // shape in GitHub's own docs) — so it is scanned too.
                if let Some(state) = open.as_mut() {
                    scan_summary(state, line.start, text, i + 1, true);
                }
                if let Some(close_at) = close_tag_offset(text) {
                    if let Some(mut state) = open.take() {
                        let close_start = line.start + close_at;
                        if let Some(summary_end) = state.summary_tag_end {
                            state.content_start = summary_end;
                        }
                        blocks.push(finalize(doc, &state, i + 1, close_start, line.end, true));
                    }
                    depth = 0;
                }
            }
            continue;
        }
        if depth == 1
            && let Some(close_at) = close_tag_offset(text)
        {
            if let Some(mut state) = open.take() {
                scan_summary(&mut state, line.start, text, i + 1, false);
                blocks.push(finalize(
                    doc,
                    &state,
                    i + 1,
                    line.start + close_at,
                    line.end,
                    true,
                ));
            }
            depth = 0;
            continue;
        }
        if is_close_tag(text) {
            match depth {
                1 => {
                    if let Some(mut state) = open.take() {
                        // A `</summary>` trailing the `</details>` tag on
                        // the closing line closes the summary; the content
                        // region must not move past the block's end, so
                        // the scan updates no content offset.
                        scan_summary(&mut state, line.start, text, i + 1, false);
                        blocks.push(finalize(doc, &state, i + 1, line.start, line.end, true));
                    }
                    depth = 0;
                }
                0 => stray_closes.push(i + 1),
                _ => depth -= 1,
            }
            continue;
        }
        let Some(state) = open.as_mut() else {
            continue;
        };
        state.end_line = i + 1;
        // The block's own summary is the first `<summary>` at depth 1;
        // a nested block's summary is its content, not the outer's.
        if depth == 1 {
            scan_summary(state, line.start, text, i + 1, true);
        }
    }
    if let Some(state) = open.take() {
        let end_line = state.end_line;
        blocks.push(finalize(doc, &state, end_line, doc.len(), doc.len(), false));
    }
    DetailsScan {
        blocks,
        stray_closes,
    }
}

/// Insert a new details block.
///
/// Without `before` the block is appended at the end of the document,
/// always starting on its own line (a blank line separates it from the
/// preceding content, and a document without a trailing newline gets
/// one). With `before = n` the block is inserted immediately before
/// block `n` (1-based); `n` must address an existing block.
///
/// The summary is mandatory and single-line. Content that would close
/// the block is rejected (see the module docs).
///
/// # Errors
///
/// - [`DetailsError::IndexOutOfRange`] when `before` does not address an
///   existing block.
/// - [`DetailsError::EmptySummary`] when `summary` is empty.
/// - [`DetailsError::SummaryMultiline`] when `summary` contains a
///   newline.
/// - [`DetailsError::ClosingTagInContent`] when a content line would
///   close the block.
pub fn details_add(
    doc: &str,
    before: Option<usize>,
    summary: &str,
    content: &str,
    ownership: crate::edit_ops::SpanOwnership,
) -> Result<DetailsChange, DetailsError> {
    let scan = details_blocks(doc);
    let count = scan.blocks.len();
    // Canonical tail order: an appended block lands before
    // `## History` / `## Comments` when either exists — History stays
    // the last section, so later history entries never split it. A
    // context that owns no managed section has no tail: an authored
    // heading there is ordinary content, so the block lands at the end.
    let tail_anchor = if ownership == crate::edit_ops::SpanOwnership::Unowned {
        None
    } else {
        let tail_anchor = scan
            .blocks
            .iter()
            .find(|block| crate::fold::is_managed_summary(&block.summary))
            .map(|block| (block.start, block.index));
        tail_anchor.or_else(|| {
            crate::parse::flat_headings(doc)
                .into_iter()
                .filter(|heading| {
                    heading.level >= 2
                        && matches!(heading.title.as_str(), "History" | "Comments")
                        && !scan
                            .blocks
                            .iter()
                            .any(|block| block.start <= heading.start && heading.start < block.end)
                })
                .map(|heading| {
                    let index = scan
                        .blocks
                        .iter()
                        .filter(|block| block.start < heading.start)
                        .count()
                        + 1;
                    (heading.start, index)
                })
                .next()
        })
    };
    let (at, index) = match before {
        Some(n) if n > 0 && n <= count => (scan.blocks[n - 1].start, n),
        Some(n) => return Err(DetailsError::IndexOutOfRange { index: n, count }),
        None => tail_anchor.unwrap_or((doc.len(), count + 1)),
    };
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(DetailsError::EmptySummary);
    }
    if summary.contains('\n') {
        return Err(DetailsError::SummaryMultiline);
    }
    if let Some(line) = closing_line_in_content(content) {
        return Err(DetailsError::ClosingTagInContent { line });
    }
    let content = normalize_content(content);
    let block = if content.is_empty() {
        format!("<details>\n<summary>{summary}</summary>\n</details>\n")
    } else {
        format!("<details>\n<summary>{summary}</summary>\n\n{content}</details>\n")
    };
    // Appends get a blank line before the block (byte-identity of the
    // surrounding content is preserved everywhere else).
    let prefix = &doc[..at];
    let separator = if prefix.is_empty() || prefix.ends_with("\n\n") {
        ""
    } else if prefix.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    // When content follows the insertion point — the canonical tail
    // heading, or the next details block — a blank line separates the
    // block from it too: the block's "surrounded by blank
    // lines" shape, and the MD022 blank before the tail heading.
    let mut text = format!("{}{}{}", &doc[..at], separator, block);
    let suffix = &doc[at..];
    if !suffix.is_empty() && !suffix.starts_with('\n') {
        text.push('\n');
    }
    text.push_str(suffix);
    Ok(DetailsChange {
        text,
        index,
        summary: summary.to_string(),
        changed: true,
    })
}

/// Replace the summary and/or content of block `index` (1-based).
///
/// Only the target block changes: the summary region (the first
/// `<summary>`…`</summary>` pair, or an insertion after the opening
/// line when the block has none) and/or the content region are replaced
/// in place, everything else byte-identical. Content is *logical* — the
/// region's leading blank separator line (a summary block's rendering
/// requirement) is preserved, and empty content renders without it. An
/// empty-string summary removes the block's summary (its line's
/// newline stays). With both arguments omitted — or matching the
/// block's current state — the op is a no-op that returns the document
/// byte-identical. Content that would close the block is rejected.
///
/// # Errors
///
/// - [`DetailsError::IndexOutOfRange`] when `index` does not address an
///   existing block.
/// - [`DetailsError::SummaryMultiline`] when `summary` contains a
///   newline.
/// - [`DetailsError::ClosingTagInContent`] when a content line would
///   close the block.
pub fn details_edit(
    doc: &str,
    index: usize,
    summary: Option<&str>,
    content: Option<&str>,
) -> Result<DetailsChange, DetailsError> {
    let scan = details_blocks(doc);
    let count = scan.blocks.len();
    if index == 0 || index > count {
        return Err(DetailsError::IndexOutOfRange { index, count });
    }
    let block = &scan.blocks[index - 1];
    // ProtectedTail guard: a block that wraps a tool-managed
    // section tail (`## History` / `## Comments`) is never editable
    // through the generic details ops — the comment/history tools are the
    // only mutation path for managed sections.
    if let Some(section) = crate::fold::managed_section_from_summary(&block.summary) {
        let (name, tool) = match section {
            crate::target::ManagedSection::History => ("History", "history"),
            crate::target::ManagedSection::Comments => ("Comments", "comment"),
            crate::target::ManagedSection::Related => ("Related", "related"),
            crate::target::ManagedSection::Subtasks => ("Subtasks", "subtask"),
        };
        return Err(DetailsError::ProtectedTail {
            index,
            section: name,
            tool,
        });
    }
    let mut text = doc.to_string();
    if let Some(summary) = summary {
        let summary = summary.trim();
        if summary.contains('\n') {
            return Err(DetailsError::SummaryMultiline);
        }
        text = apply_summary_edit(&text, block, summary);
    }
    if let Some(content) = content {
        if let Some(line) = closing_line_in_content(content) {
            return Err(DetailsError::ClosingTagInContent { line });
        }
        // Re-locate the block after any summary edit (offsets shift);
        // block indices never change.
        let scan = details_blocks(&text);
        let block = &scan.blocks[index - 1];
        let new_content = normalize_content(content);
        // The region of a block with a summary starts with the blank
        // separator line after `</summary>` (required for GitHub's
        // markdown rendering inside the block). That separator is a
        // property of the block, not of the content: strip it for the
        // comparison and restore it on write, so a logical-content
        // edit — and its byte-identical no-op — round-trips.
        let region = &text[block.content_start..block.content_end];
        let (logical_region, has_separator) = if block.has_summary {
            match region.strip_prefix("\r\n") {
                Some(rest) => (rest, true),
                None => match region.strip_prefix('\n') {
                    Some(rest) => (rest, true),
                    None => (region, false),
                },
            }
        } else {
            (region, false)
        };
        if new_content != logical_region {
            let mut out = String::with_capacity(text.len());
            out.push_str(&text[..block.content_start]);
            // Restore the separator for non-empty content (empty
            // content renders without it, matching `details_add`).
            if has_separator && !new_content.is_empty() {
                out.push('\n');
            }
            out.push_str(&new_content);
            out.push_str(&text[block.content_end..]);
            text = out;
        }
    }
    let scan = details_blocks(&text);
    let block = &scan.blocks[index - 1];
    Ok(DetailsChange {
        summary: block.summary.clone(),
        changed: text != doc,
        index,
        text,
    })
}

/// Remove block `index` (1-based) entirely, including its trailing blank
/// line.
///
/// The junction is normalized so the block's neighbors never merge into
/// one paragraph: when neither side already provides a blank line, one
/// is restored between them.
///
/// # Errors
///
/// [`DetailsError::IndexOutOfRange`] when `index` does not address an
/// existing block.
pub fn details_remove(doc: &str, index: usize) -> Result<DetailsChange, DetailsError> {
    let scan = details_blocks(doc);
    let count = scan.blocks.len();
    if index == 0 || index > count {
        return Err(DetailsError::IndexOutOfRange { index, count });
    }
    let block = &scan.blocks[index - 1];
    // ProtectedTail guard: a block wrapping a tool-managed
    // section tail cannot be removed through the generic details ops.
    if let Some(section) = crate::fold::managed_section_from_summary(&block.summary) {
        let (name, tool) = match section {
            crate::target::ManagedSection::History => ("History", "history"),
            crate::target::ManagedSection::Comments => ("Comments", "comment"),
            crate::target::ManagedSection::Related => ("Related", "related"),
            crate::target::ManagedSection::Subtasks => ("Subtasks", "subtask"),
        };
        return Err(DetailsError::ProtectedTail {
            index,
            section: name,
            tool,
        });
    }
    let summary = block.summary.clone();
    // Consume the closing-tag line ending and any blank lines after the
    // block; `\r` is consumed too so CRLF documents are handled.
    let mut end = block.end;
    while matches!(doc.as_bytes().get(end), Some(b'\n' | b'\r')) {
        end += 1;
    }
    let prefix = &doc[..block.start];
    let suffix = &doc[end..];
    let separator = if prefix.is_empty() || suffix.is_empty() || prefix.ends_with("\n\n") {
        ""
    } else if prefix.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    Ok(DetailsChange {
        text: format!("{prefix}{separator}{suffix}"),
        index,
        summary,
        changed: true,
    })
}

/// Normalize content for splicing: empty stays empty, otherwise the
/// content ends with exactly one newline (so the `</details>` line
/// always starts on its own line).
fn normalize_content(content: &str) -> String {
    let content = content.trim_end_matches('\n');
    if content.is_empty() {
        return String::new();
    }
    format!("{content}\n")
}

/// Apply a summary edit to `text` for `block` (from the pre-edit scan):
/// replace the summary region in place, insert a fresh summary line
/// when the block has none, or remove the summary when `summary` is
/// empty. Returns the mutated text (byte-identical when the edit is a
/// no-op).
fn apply_summary_edit(text: &str, block: &DetailsBlock, summary: &str) -> String {
    let Some((start, end)) = summary_region(text, block) else {
        // No summary: insert a fresh summary line after the opening
        // line.
        let line = format!("<summary>{summary}</summary>\n");
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..block.content_start]);
        out.push_str(&line);
        out.push_str(&text[block.content_start..]);
        return out;
    };
    if summary.is_empty() {
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..start]);
        out.push_str(&text[end..]);
        return out;
    }
    let replacement = format!("<summary>{summary}</summary>");
    if text[start..end] == replacement {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    out.push_str(&replacement);
    out.push_str(&text[end..]);
    out
}

/// The byte region of the block's summary tag pair in `text`, or `None`
/// when the block has no summary. An unclosed summary spans from its
/// tag to the block's content end (the summary swallows the content;
/// removing it removes the swallowed text too).
const fn summary_region(text: &str, block: &DetailsBlock) -> Option<(usize, usize)> {
    if !block.has_summary {
        return None;
    }
    let start = block.summary_tag_start;
    let end = if block.summary_closed {
        block.summary_tag_end
    } else {
        block.content_end
    };
    // Offsets came from a pre-edit scan of the same document; guard
    // against drift defensively.
    if start == 0 || end == 0 || start >= end || end > text.len() {
        return None;
    }
    Some((start, end))
}
