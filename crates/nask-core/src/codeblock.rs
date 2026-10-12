// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Fenced code-block editing: extraction, add, edit, remove.
//!
//! Code blocks in docs are edited through four pure functions over a
//! document string — [`codeblocks`] (read), [`codeblock_add`],
//! [`codeblock_edit`] and [`codeblock_remove`] (write) — so both the CLI
//! and the MCP server share one implementation.
//!
//! # Scope
//!
//! Only **fenced** code blocks (` ``` ` and `~~~` fences) are addressed.
//! Indented code blocks are not listed and cannot be targeted. The ops
//! operate on the full document text (frontmatter included, treated as an
//! opaque prefix): block indices and line numbers are document-relative,
//! matching how agents see the file.
//!
//! Fenced blocks nested inside blockquote containers (`> ` markers, any
//! depth) are scanned with their container markers stripped per `CommonMark`
//! §5.1: `content` excludes the blockquote `>` markers and the closing
//! fence is recognized behind them, exactly as the parser sees the inner
//! block. List-item indentation is *not* stripped (kept verbatim, see
//! `FENCE_MATRIX` in `tests/codeblock_test.rs`). A fence padded to a
//! list-item content column (≥ 4 spaces, list depth ≥ 2) is scanned as
//! closed too: a closing fence is matched RELATIVE TO ITS CONTAINER — after
//! the blockquote/list-item chain is stripped (tabs expanded to §2 stops,
//! with tab remainders carried), the fence may be preceded by fewer than
//! four columns of indentation; the opener fence's own column does not
//! raise the bound.
//!
//! The write ops are container-aware on container-nested targets:
//! a supplied content swap or a
//! before-insertion is re-prefixed with the target's raw opener prefix so
//! the emitted block stays inside its container (blockquote `>` marker
//! chain or list-item padding), and a remove consumes the opener line's
//! prefix span so no orphan bare marker/indent line survives. A real edit
//! preserves the opening fence line's original line ending (CRLF kept).
//! Bare column-0 targets keep the established semantics byte-for-byte.
//!
//! # Language handling
//!
//! [`CODEBLOCK_LANGS`] is the curated allow-list; `text` is the default
//! when no language is given and [`suggest_lang`] has no guess. The
//! suggestion is best-effort and never blocks — the caller decides, and
//! the final language is reported back through [`CodeBlockChange::lang`]
//! and [`CodeBlockChange::suggested`] so agents can see it.
//!
//! The CLI (`nask doc codeblock add`) and MCP (`doc_codeblock_add`)
//! surfaces REQUIRE an explicit language and
//! never fall back to this default: they validate the argument against
//! [`CODEBLOCK_LANGS`] at the boundary and expose the list in their
//! help/completion and tool metadata. The `text`/suggestion default
//! here serves programmatic library callers only.
//!
//! # Source preservation
//!
//! Add/edit/remove only touch the target block: everything else is
//! byte-identical. Edits preserve the block's own fence style (backticks
//! vs tildes, fence length). An edit whose language and content both
//! match the block's current state is a no-op that returns the input
//! unchanged.
//!
//! # Fence-closing content is rejected (design decision)
//!
//! Content containing a line that would terminate the block's fence
//! (fewer than four columns of container-relative indentation after the
//! block's container markers are stripped, then a run of the fence
//! character at least as long as the fence, then only whitespace — the
//! exact condition under which any `CommonMark` parser closes the block)
//! is rejected with [`CodeBlockError::ClosingFenceInContent`] naming the
//! content line and the offending fence column, rather than auto-widening
//! the fence.
//! Auto-widening would silently change the emitted fence and could produce
//! output the caller did not ask for; rejection keeps the ops deterministic
//! and loud, matching nask's "loud errors" convention. Lines with trailing
//! text after the run (e.g. `` ```python ``) are content per `CommonMark`
//! and are allowed.
//!
//! # Removal
//!
//! [`codeblock_remove`] deletes the block and its trailing blank line,
//! then normalizes the junction so the neighbors never merge into one
//! paragraph: a single blank line is restored between them when neither
//! side already provides one.

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use std::borrow::Cow;
use thiserror::Error;

/// The curated fence-language allow-list (`text` is the default when the
/// language is omitted). Exact-match only: no case folding, no aliases.
pub const CODEBLOCK_LANGS: &[&str] = &[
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

/// Whether `lang` is in the curated [`CODEBLOCK_LANGS`] list (exact match).
#[must_use]
pub fn is_valid_lang(lang: &str) -> bool {
    CODEBLOCK_LANGS.contains(&lang)
}

/// Best-effort language guess for `content`, or `None` when nothing
/// matches (the caller then defaults to `text`).
///
/// Heuristics, in order: first non-whitespace char `{` → `json`; any line
/// matching `key: value` → `yaml`; a line starting with `fn ` / `let ` or
/// containing `->` → `rust`; a `#!/` first line → `sh`; first
/// non-whitespace char `<` → `html`. Always returns a curated language.
#[must_use]
pub fn suggest_lang(content: &str) -> Option<&'static str> {
    let trimmed = content.trim_start();
    if trimmed.starts_with('{') {
        return Some("json");
    }
    for line in content.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = line.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '-');
        if rest
            .strip_prefix(':')
            .is_some_and(|after| after.trim_start().chars().next().is_some())
        {
            return Some("yaml");
        }
    }
    for line in content.lines() {
        let line = line.trim_start();
        if line.starts_with("fn ") || line.starts_with("let ") || line.contains("->") {
            return Some("rust");
        }
    }
    if content
        .lines()
        .next()
        .is_some_and(|line| line.trim_start().starts_with("#!"))
    {
        return Some("sh");
    }
    if trimmed.starts_with('<') {
        return Some("html");
    }
    None
}

/// One fenced code block, in document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBlock {
    /// 1-based index in document order (fenced blocks only).
    pub index: usize,
    /// First whitespace-separated token of the info string (empty when the
    /// fence has no language). Reported as written — not validated against
    /// [`CODEBLOCK_LANGS`]; validation happens on add/edit.
    pub lang: String,
    /// Raw content of the block as the parser sees it, between the opening
    /// and closing fence lines (line endings included; `\r` preserved
    /// verbatim). For a block nested in blockquote containers, the leading
    /// `>` markers are stripped per `CommonMark` §5.1.
    pub content: String,
    /// 1-based document line of the opening fence.
    pub start_line: usize,
    /// 1-based document line of the closing fence — or of the last content
    /// line when the block is unterminated.
    pub end_line: usize,
    /// Byte offset of the opening fence's first character.
    pub start: usize,
    /// Byte offset just past the closing fence (its trailing whitespace
    /// included) — or the end of the document for an unterminated block.
    pub end: usize,
    /// Whether the block has a closing fence. `false` = unterminated: the
    /// block runs to the end of the document.
    pub closed: bool,
}

/// The outcome of a code-block write op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBlockChange {
    /// The full mutated document text.
    pub text: String,
    /// 1-based index of the affected block (for `add`: the new block's
    /// position).
    pub index: usize,
    /// The block's language after the op (for `remove`: the removed
    /// block's language).
    pub lang: String,
    /// Whether `lang` came from [`suggest_lang`] because none was given.
    pub suggested: bool,
    /// The heuristic suggestion (present exactly when `suggested` is
    /// true).
    pub suggestion: Option<String>,
    /// Whether the document actually changed. `false` = the input was
    /// returned byte-identical (a no-op edit).
    pub changed: bool,
}

/// Errors from the code-block ops.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CodeBlockError {
    /// The block index addressed a block that does not exist. `count` is
    /// the number of blocks in the document.
    #[error("code block index {index} out of range (have {count})")]
    IndexOutOfRange {
        /// The invalid 1-based index.
        index: usize,
        /// Number of fenced blocks in the document.
        count: usize,
    },
    /// The language is not in the curated list.
    #[error("invalid language {lang:?} (valid: {valid})")]
    InvalidLang {
        /// The rejected language.
        lang: String,
        /// Comma-separated list of valid languages.
        valid: String,
    },
    /// A content line would terminate the block's fence (see the module
    /// docs for the exact condition). `column` is the offending fence's
    /// absolute column once the content line is re-prefixed into the
    /// target's container (the guard rider).
    #[error("content line {line} would close the code fence (fence column {column})")]
    ClosingFenceInContent {
        /// 1-based line number within the content (not the document).
        line: usize,
        /// Absolute column of the closing fence on the emitted line.
        column: usize,
    },
    /// The block lies inside the `## Comments` span — the threaded comment
    /// section. Removing or editing it would corrupt the comment thread;
    /// comments are tool-managed through the `doc comment` / `issue
    /// comment` ops.
    #[error(
        "cannot modify code block {index}: it lies inside the `## Comments` section, which \
         holds the comment thread (comments are tool-managed; use `doc comment add` to post)"
    )]
    ProtectedComments {
        /// The 1-based block index the caller addressed.
        index: usize,
    },
    /// An add would land inside the `## Comments` span: appending at the
    /// document end of a section that reaches EOF, anchoring before a
    /// block inside the span, or targeting the managed section itself
    /// would join (or split) the comment thread.
    #[error(
        "cannot add a code block into the `## Comments` section, which holds the comment \
         thread (comments are tool-managed; use `doc comment add` to post)"
    )]
    ProtectedCommentsAdd,
    /// A section-path add whose path names or resolves into the managed
    /// `## Comments` span: the span door — the refused path, the reason,
    /// and the one channel for comment content.
    #[error("{message}")]
    ProtectedCommentsSpan {
        /// The span-door refusal text, the refused path included.
        message: String,
    },
    /// The section path did not resolve to a section (a
    /// section-targeted add).
    #[error("section not found: {0}")]
    SectionNotFound(String),
}

/// A fenced block found by the scan: its span, info string, and the
/// container chain it opened inside.
struct FencedSpan {
    start: usize,
    end: usize,
    info: String,
    chain: Vec<ChainStep>,
}

/// Walk pulldown's events once, collecting every fenced block with the
/// container chain active at its opening fence: a closing
/// fence's indentation is measured relative to the CONTAINING block, so the
/// chain is recorded and replayed on the closer line (`scan_containers`
/// semantics).
fn fenced_spans(doc: &str) -> Vec<FencedSpan> {
    let mut out = Vec::new();
    let mut pending: Option<(usize, String, Vec<ChainStep>)> = None;
    let mut chain: Vec<ChainStep> = Vec::new();
    for (event, range) in Parser::new(doc).into_offset_iter() {
        match event {
            Event::Start(Tag::BlockQuote(_)) => chain.push(ChainStep::Quote),
            Event::End(TagEnd::BlockQuote(_) | TagEnd::Item) => {
                chain.pop();
            }
            Event::Start(Tag::Item) => chain.push(ChainStep::Item {
                column: item_content_column(doc, range.start, &chain),
            }),
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                pending = Some((range.start, info.to_string(), chain.clone()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((start, info, chain_at_start)) = pending.take() {
                    out.push(FencedSpan {
                        start,
                        end: range.end,
                        info,
                        chain: chain_at_start,
                    });
                }
            }
            _ => {}
        }
    }
    // pulldown always emits a matching End event (probe-verified), but
    // finalize defensively so an unterminated block is never lost.
    if let Some((start, info, chain_at_start)) = pending.take() {
        out.push(FencedSpan {
            start,
            end: doc.len(),
            info,
            chain: chain_at_start,
        });
    }
    out
}

/// List the fenced code blocks of a document, in document order.
///
/// Fences may be backticks or tildes with any info string; an unterminated
/// fence is reported as an open block (`closed: false`) running to the end
/// of the document.
#[must_use]
pub fn codeblocks(doc: &str) -> Vec<CodeBlock> {
    fenced_spans(doc)
        .into_iter()
        .enumerate()
        .map(|(position, span)| {
            build_block(
                doc,
                position + 1,
                &span.info,
                span.start,
                span.end,
                &span.chain,
            )
        })
        .collect()
}

/// The container chain of the fenced block starting at `fence_start` (empty
/// for a column-0 block or when no block starts there) — the content
/// guard's view of the target's containers.
fn block_chain(doc: &str, fence_start: usize) -> Vec<ChainStep> {
    fenced_spans(doc)
        .into_iter()
        .find(|span| span.start == fence_start)
        .map_or_else(Vec::new, |span| span.chain)
}

/// Insert a new fenced code block.
///
/// Without `before` the block is appended at the end of the document,
/// always starting on its own line (a blank line separates it from the
/// preceding content, and a document without a trailing newline gets one).
/// With `before = n` the block is inserted immediately before block `n`
/// (1-based); `n` must address an existing block.
///
/// The language defaults to `text`, or to a [`suggest_lang`] guess from
/// the content when one matches. Content that would close the ` ``` `
/// fence is rejected (see the module docs).
///
/// # Errors
///
/// - [`CodeBlockError::IndexOutOfRange`] when `before` does not address an
///   existing block.
/// - [`CodeBlockError::InvalidLang`] when `lang` is not in the curated
///   list.
/// - [`CodeBlockError::ClosingFenceInContent`] when a content line would
///   terminate the fence.
pub fn codeblock_add(
    doc: &str,
    before: Option<usize>,
    lang: Option<&str>,
    content: &str,
) -> Result<CodeBlockChange, CodeBlockError> {
    let blocks = codeblocks(doc);
    let count = blocks.len();
    let (at, index) = match before {
        Some(n) if n > 0 && n <= count => (blocks[n - 1].start, n),
        Some(n) => return Err(CodeBlockError::IndexOutOfRange { index: n, count }),
        None => (doc.len(), count + 1),
    };
    reject_comments_insert(doc, at)?;
    let (lang, suggested, suggestion) = resolve_lang(lang, content);
    validate_lang(&lang)?;
    // A before-insertion targets the block at `at` (its fence byte offset).
    // When that target is container-nested (a blockquote marker chain or
    // list-item padding), the new block is emitted with every line
    // re-prefixed by the target's raw opener prefix AND inserted before the
    // whole quoted line, so the target keeps its own container prefix as a
    // discrete block. Bare column-0 targets keep the
    // bare render at `at` — byte-identical.
    let (insert_at, prefix) = if before.is_some() && has_container_prefix(doc, at) {
        let line_start = doc[..at].rfind('\n').map_or(0, |i| i + 1);
        (line_start, container_prefix(doc, at))
    } else {
        (at, "")
    };
    // The new block lives in the target's container position: its guard
    // chain is the target block's chain (empty for a column-0 target).
    let chain = block_chain(doc, at);
    if let Some((line, column)) = fence_closing_line(content, '`', 3, prefix, &chain) {
        return Err(CodeBlockError::ClosingFenceInContent { line, column });
    }
    let block = render_block_in_container(&lang, content, prefix);
    let separator = if insert_at == doc.len() {
        if doc.is_empty() || doc.ends_with("\n\n") {
            ""
        } else if doc.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        }
    } else {
        ""
    };
    let text = format!(
        "{}{}{}{}",
        &doc[..insert_at],
        separator,
        block,
        &doc[insert_at..]
    );
    Ok(CodeBlockChange {
        text,
        index,
        lang,
        suggested,
        suggestion,
        changed: true,
    })
}

/// Insert a new fenced code block at the end of the section named by
/// `section_path`: the block lands inside the section,
/// clamped against the managed History/Comments tail, so an add can never
/// reach into the protected managed region. Language resolution, fence
/// validation, and the `CodeBlockChange` report mirror [`codeblock_add`];
/// `index` is the new block's 1-based document-order position (for
/// follow-up `codeblock_edit` / `codeblock_remove` addressing).
///
/// # Errors
///
/// - [`CodeBlockError::SectionNotFound`] when the section path does not
///   resolve.
/// - [`CodeBlockError::InvalidLang`] when `lang` is not in the curated
///   list.
/// - [`CodeBlockError::ClosingFenceInContent`] when a content line would
///   terminate the fence.
pub fn codeblock_add_to_section(
    doc: &str,
    section_path: &[&str],
    lang: Option<&str>,
    content: &str,
) -> Result<CodeBlockChange, CodeBlockError> {
    let (lang, suggested, suggestion) = resolve_lang(lang, content);
    validate_lang(&lang)?;
    // A path naming or resolving into the managed `## Comments` span takes
    // the span door — the span is a tool-owned thread, not part of the
    // document section model. The typed (element) ops serve managed kinds
    // only, so the door stays armed here. The codeblock-shaped refusal
    // below stays for adds that merely overlap the span's range from an
    // ancestor section.
    if let Some(message) = crate::edit_ops::span_write_refusal(
        doc,
        section_path,
        crate::edit_ops::SpanOwnership::Managed,
    ) {
        return Err(CodeBlockError::ProtectedCommentsSpan { message });
    }
    // A path that resolves into the `## Comments` span targets the comment
    // thread: the add is refused like an in-span edit/remove, rather than
    // silently redirected away by the tail clamp.
    if let (Some((start, end)), Some((span_start, span_end))) = (
        crate::parse::section_by_path(doc, section_path),
        crate::comment::comments_span(doc),
    ) && start < span_end
        && end > span_start
    {
        return Err(CodeBlockError::ProtectedCommentsAdd);
    }
    if let Some((line, column)) = fence_closing_line(content, '`', 3, "", &[]) {
        return Err(CodeBlockError::ClosingFenceInContent { line, column });
    }
    let block = render_block(&lang, content);
    let (text, at) = crate::edit_ops::insert_block_into_section(doc, section_path, &block)
        .map_err(|error| CodeBlockError::SectionNotFound(error.to_string()))?;
    // Document-order index: blocks starting before the insertion point,
    // plus the new block itself.
    let index = codeblocks(doc).iter().filter(|b| b.start < at).count() + 1;
    Ok(CodeBlockChange {
        text,
        index,
        lang,
        suggested,
        suggestion,
        changed: true,
    })
}

/// Replace the language and/or content of block `index` (1-based).
///
/// Only the target block changes; its fence style (character and length)
/// is preserved. With `lang` omitted, the language stays unchanged unless
/// `content` is given, in which case a [`suggest_lang`] guess from the new
/// content replaces it. With both omitted the op is a no-op that returns
/// the document byte-identical. An unterminated block's content runs to
/// the end of the document and is replaced the same way.
///
/// # Errors
///
/// - [`CodeBlockError::IndexOutOfRange`] when `index` does not address an
///   existing block.
/// - [`CodeBlockError::InvalidLang`] when `lang` is not in the curated
///   list.
/// - [`CodeBlockError::ClosingFenceInContent`] when a content line would
///   terminate the block's own fence.
///
/// # Panics
///
/// Never in practice: the fenced-block invariant (every block from
/// [`codeblocks`] starts with a fence) is checked by construction at the
/// one `expect` inside, which documents its own justification.
pub fn codeblock_edit(
    doc: &str,
    index: usize,
    lang: Option<&str>,
    content: Option<&str>,
) -> Result<CodeBlockChange, CodeBlockError> {
    let blocks = codeblocks(doc);
    let count = blocks.len();
    if index == 0 || index > count {
        return Err(CodeBlockError::IndexOutOfRange { index, count });
    }
    let block = &blocks[index - 1];
    reject_comments_block(doc, &blocks, index)?;
    let block_text = &doc[block.start..block.end];
    // Justified `expect`: `blocks` came from `codeblocks()` above, which
    // only emits fenced blocks — a block here always starts with a fence.
    #[expect(
        clippy::expect_used,
        reason = "blocks from codeblocks() always start with a fence"
    )]
    let (fence_char, fence_len) = fence_run(block_text).expect("fenced block starts with a fence");
    let content_start = block.start + block_text.find('\n').map_or(block_text.len(), |i| i + 1);
    let closing_start = if block.closed {
        block.end - block_text.rsplit('\n').next().unwrap_or("").len()
    } else {
        block.end
    };
    let old_content = &doc[content_start..closing_start];
    // The target's raw opener prefix (blockquote marker chain or item
    // padding; empty for plain blocks): used to re-prefix a caller-supplied
    // content swap so it stays inside its container.
    // Lang-only edits keep the raw `old_content` verbatim.
    let prefix = container_prefix(doc, block.start);

    let (lang, suggested, suggestion) = match lang {
        Some(lang) => (lang.to_string(), false, None),
        None => match content {
            Some(new_content) => match suggest_lang(new_content) {
                Some(s) => (s.to_string(), true, Some(s.to_string())),
                None => (block.lang.clone(), false, None),
            },
            None => (block.lang.clone(), false, None),
        },
    };
    validate_lang(&lang)?;
    let new_content = content.unwrap_or(old_content);
    // The guard simulates the emitted line: a supplied content swap is
    // re-prefixed with the target's raw container prefix, while a lang-only
    // edit keeps the raw content verbatim (container markers already in
    // place), so it is checked unprefixed — both against the target's real
    // container chain.
    let guard_prefix = if content.is_some() { prefix } else { "" };
    let chain = block_chain(doc, block.start);
    if let Some((line, column)) =
        fence_closing_line(new_content, fence_char, fence_len, guard_prefix, &chain)
    {
        return Err(CodeBlockError::ClosingFenceInContent { line, column });
    }
    // The caller supplies the marker-stripped content the scanner reports;
    // equality against `block.content` (not the raw container-marked slice)
    // is the no-op test for a supplied content swap.
    let unchanged = if content.is_some() {
        lang == block.lang && new_content == block.content
    } else {
        lang == block.lang && new_content == old_content
    };
    if unchanged {
        return Ok(CodeBlockChange {
            text: doc.to_string(),
            index,
            lang,
            suggested,
            suggestion,
            changed: false,
        });
    }

    let fence: String = std::iter::repeat_n(fence_char, fence_len).collect();
    // Preserve the opening fence line's original line ending so a real edit
    // of a CRLF block does not half-normalize the opener to LF; new content
    // keeps the caller's own line endings.
    let opener_eol = if block_text.split('\n').next().unwrap_or("").ends_with('\r') {
        "\r\n"
    } else {
        "\n"
    };
    let tail = if new_content.is_empty() || new_content.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let replacement = if content.is_some() {
        format!(
            "{fence}{lang}{opener_eol}{}{tail}",
            prefix_content_lines(new_content, prefix)
        )
    } else {
        // Lang-only: the raw content already carries its container markers.
        format!("{fence}{lang}{opener_eol}{new_content}{tail}")
    };
    let closing = if block.closed {
        &doc[closing_start..block.end]
    } else {
        ""
    };
    let text = format!(
        "{}{}{}{}",
        &doc[..block.start],
        replacement,
        closing,
        &doc[block.end..]
    );
    Ok(CodeBlockChange {
        text,
        index,
        lang,
        suggested,
        suggestion,
        changed: true,
    })
}

/// Remove block `index` (1-based) entirely, including its trailing blank
/// line.
///
/// The junction is normalized so the block's neighbors never merge into
/// one paragraph: when neither side already provides a blank line, one is
/// restored between them.
///
/// # Errors
///
/// [`CodeBlockError::IndexOutOfRange`] when `index` does not address an
/// existing block.
pub fn codeblock_remove(doc: &str, index: usize) -> Result<CodeBlockChange, CodeBlockError> {
    let blocks = codeblocks(doc);
    let count = blocks.len();
    if index == 0 || index > count {
        return Err(CodeBlockError::IndexOutOfRange { index, count });
    }
    let block = &blocks[index - 1];
    reject_comments_block(doc, &blocks, index)?;
    // A container-nested block's opener prefix (blockquote `>` marker or
    // item padding) lives on the line before `block.start`: consume from
    // the line start so no orphan bare prefix line survives. Plain
    // blocks keep `block.start` — byte-identical.
    let remove_start = if has_container_prefix(doc, block.start) {
        doc[..block.start].rfind('\n').map_or(0, |i| i + 1)
    } else {
        block.start
    };
    // Consume the closing-fence line ending and any blank lines after the
    // block; `\r` is consumed too so CRLF documents are handled.
    let mut end = block.end;
    while matches!(doc.as_bytes().get(end), Some(b'\n' | b'\r')) {
        end += 1;
    }
    let prefix = &doc[..remove_start];
    let suffix = &doc[end..];
    let separator = if prefix.is_empty() || suffix.is_empty() || prefix.ends_with("\n\n") {
        ""
    } else if prefix.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    Ok(CodeBlockChange {
        text: format!("{prefix}{separator}{suffix}"),
        index,
        lang: block.lang.clone(),
        suggested: false,
        suggestion: None,
        changed: true,
    })
}

/// Reject an op whose target block lies inside the `## Comments` span.
/// The span is the whole managed section — element headings, attribution
/// lines, and verbatim bodies — so a fenced block in it is comment content
/// that `codeblock list` shows like any other, and removing/editing it
/// would corrupt the thread. The guard is unconditional — even a no-op
/// edit is rejected, so an agent can never open the door to a corrupting
/// edit.
fn reject_comments_block(
    doc: &str,
    blocks: &[CodeBlock],
    index: usize,
) -> Result<(), CodeBlockError> {
    let Some((span_start, span_end)) = crate::comment::comments_span(doc) else {
        return Ok(());
    };
    let inside = blocks
        .get(index.wrapping_sub(1))
        .is_some_and(|block| block.start >= span_start && block.start < span_end);
    if inside {
        return Err(CodeBlockError::ProtectedComments { index });
    }
    Ok(())
}

/// Reject an add whose insertion point `at` lands inside the `## Comments`
/// span. The span is half-open, but a point at its end appends into the
/// section when the section reaches EOF (no terminator follows): the new
/// block would join the last comment's body, and a line-based element scan
/// then reads any `### comment-<id>` line in it as a new element. The whole
/// span is protected for inserts, not just existing fence ranges.
fn reject_comments_insert(doc: &str, at: usize) -> Result<(), CodeBlockError> {
    let Some((span_start, span_end)) = crate::comment::comments_span(doc) else {
        return Ok(());
    };
    let inside = at >= span_start && (at < span_end || span_end == doc.len());
    if inside {
        return Err(CodeBlockError::ProtectedCommentsAdd);
    }
    Ok(())
}

/// Build the [`CodeBlock`] record for the block spanning `start..end`.
///
/// `chain` is the container chain the block opened inside (the blockquote
/// and list-item steps active at its opening fence), used to recognize the
/// closing fence.
fn build_block(
    doc: &str,
    index: usize,
    info: &str,
    start: usize,
    end: usize,
    chain: &[ChainStep],
) -> CodeBlock {
    let block_text = &doc[start..end];
    let lang = info
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    let content_start = start + block_text.find('\n').map_or(block_text.len(), |i| i + 1);
    let last_line = block_text.rsplit('\n').next().unwrap_or("");
    let (fence_char, fence_len) = fence_run(block_text).unwrap_or(('`', 3));
    // The block may sit inside one or more blockquote containers: pulldown
    // reports the span starting at the fence itself, so every content and
    // closing line still carries the `>` markers (CommonMark §5.1 strips
    // them only conceptually). Strip `depth` marker levels before testing
    // the closing fence, and from the content, so the inner fenced block is
    // scanned as the parser sees it. Non-blockquote fences (depth 0) are
    // byte-identical to the pre-container-aware scan.
    let depth = blockquote_depth(doc, start);
    // A closing fence is measured relative to its CONTAINING block
    // (CommonMark §4.5 + §2): after the container chain is
    // stripped (blockquote markers with their one-column optional space,
    // list-item content columns, tabs expanded to §2 stops with remainders
    // carried), the fence may be preceded by fewer than four columns of
    // indentation. The chain replay reproduces pulldown-cmark 0.13.4's
    // `scan_containers` byte arithmetic, including the `>\t` remainder
    // (a tab-marker's unscanned columns count toward the closer's indent).
    // The opener fence's own column does NOT raise the bound: a closer may
    // sit below it as long as it is within the container's three-column
    // allowance.
    //
    // A span whose whole text is the opener line alone (a bare fence at
    // end-of-text, nothing after it) carries no closing fence: the lone
    // opener line must not be read as its own closer, or `closing_start`
    // lands before `content_start` and the content slice inverts. Such a
    // block is open with empty content — a closer line always follows the
    // opener on a later line.
    let closed = block_text.contains('\n')
        && closing_fence_column(last_line, fence_char, fence_len, chain).is_some();
    let closing_start = if closed { end - last_line.len() } else { end };
    let content = if depth == 0 {
        doc[content_start..closing_start].to_string()
    } else {
        doc[content_start..closing_start]
            .split('\n')
            .map(|line| strip_blockquote_markers(line, depth))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let start_line = 1 + doc[..start].bytes().filter(|&b| b == b'\n').count();
    let end_line = 1 + doc[..floor_char_boundary(doc, end.saturating_sub(1))]
        .bytes()
        .filter(|&b| b == b'\n')
        .count();
    CodeBlock {
        index,
        lang,
        content,
        start_line,
        end_line,
        start,
        end,
        closed,
    }
}

/// The raw text of the opening fence line's prefix — everything from the
/// line start up to the fence's first character (pulldown already stripped
/// those containers). For a blockquote-nested block this is the `>` marker
/// chain (`> `, `> > `, …, optionally list-indent-prefixed); for a
/// list-item-indented (or indented) fence it is blank padding; for a plain
/// block it is empty.
fn container_prefix(doc: &str, fence_start: usize) -> &str {
    let line_start = doc[..fence_start].rfind('\n').map_or(0, |i| i + 1);
    &doc[line_start..fence_start]
}

/// Whether the block at `fence_start` sits inside a container: a blockquote
/// marker chain, list-item padding, or bare indentation. The write ops use
/// this as the trigger to re-prefix emitted lines with the opener's
/// [`container_prefix`] so the block stays inside its container.
fn has_container_prefix(doc: &str, fence_start: usize) -> bool {
    !container_prefix(doc, fence_start).is_empty()
}

/// One container step of the chain a fenced block opens inside
/// closing-fence indentation is measured relative to the
/// containing block, so the scanner replays this chain on the closer line
/// exactly as pulldown-cmark's `scan_containers` consumes it.
#[derive(Clone, Debug)]
enum ChainStep {
    /// A blockquote marker level: up to three leading spaces, `>`, then up
    /// to one whitespace column (`CommonMark` §5.1).
    Quote,
    /// A list item whose content starts at absolute column `column`.
    Item { column: usize },
}

/// A scanner over one line replicating pulldown-cmark's `LineStart` column
/// arithmetic (`scanners.rs`): spaces advance one column; a tab advances to
/// the next multiple-of-4 stop measured in bytes since the last tab; and a
/// partially consumed tab leaves its unscanned columns available to later
/// scans (the remainder the `>\t` finding surfaced). `column` tracks the
/// cursor's absolute column across consumed bytes and pending remainders.
#[derive(Clone)]
struct LineScan<'a> {
    bytes: &'a [u8],
    ix: usize,
    tab_start: usize,
    spaces_remaining: usize,
    column: usize,
}

impl<'a> LineScan<'a> {
    /// A scan starting at the beginning of `line`.
    const fn new(line: &'a str) -> Self {
        Self {
            bytes: line.as_bytes(),
            ix: 0,
            tab_start: 0,
            spaces_remaining: 0,
            column: 0,
        }
    }

    /// Consume up to `n_space` whitespace columns, returning the unused
    /// remainder (pulldown's `scan_space_inner`).
    fn scan_space_inner(&mut self, mut n_space: usize) -> usize {
        let n_from_remaining = self.spaces_remaining.min(n_space);
        self.spaces_remaining -= n_from_remaining;
        self.column += n_from_remaining;
        n_space -= n_from_remaining;
        while n_space > 0 && self.ix < self.bytes.len() {
            match self.bytes[self.ix] {
                b' ' => {
                    self.ix += 1;
                    self.column += 1;
                    n_space -= 1;
                }
                b'\t' => {
                    let spaces = 4 - (self.ix - self.tab_start) % 4;
                    self.ix += 1;
                    self.tab_start = self.ix;
                    let consumed = spaces.min(n_space);
                    self.column += consumed;
                    n_space -= consumed;
                    self.spaces_remaining = spaces - consumed;
                }
                _ => break,
            }
        }
        n_space
    }

    /// Whether all `n_space` columns were consumed.
    fn scan_space(&mut self, n_space: usize) -> bool {
        self.scan_space_inner(n_space) == 0
    }

    /// Consume up to `n_space` columns, returning how many were consumed.
    fn scan_space_upto(&mut self, n_space: usize) -> usize {
        n_space - self.scan_space_inner(n_space)
    }

    /// Consume `ch` when it is next.
    fn scan_ch(&mut self, ch: u8) -> bool {
        if self.bytes.get(self.ix) == Some(&ch) {
            self.ix += 1;
            self.column += 1;
            true
        } else {
            false
        }
    }

    /// Advance over `len` ASCII bytes (the list-marker scan; each byte is
    /// one column).
    fn skip_bytes(&mut self, len: usize) {
        let consumed = len.min(self.bytes.len() - self.ix);
        self.ix += consumed;
        self.column += consumed;
    }

    /// Whether the cursor is at the end of the line (or input).
    fn is_at_eol(&self) -> bool {
        self.bytes
            .get(self.ix)
            .is_none_or(|&ch| ch == b'\r' || ch == b'\n')
    }

    /// A blockquote marker (`>` plus up to one whitespace column).
    fn scan_blockquote_marker(&mut self) -> bool {
        if self.scan_ch(b'>') {
            let _ = self.scan_space(1);
            true
        } else {
            false
        }
    }
}

/// Consume whitespace until the cursor reaches absolute column `column` —
/// pulldown's `ListItem(indent)` consumption expressed against the item's
/// content column. Returns `false` when the line runs out first.
fn consume_to_column(scan: &mut LineScan<'_>, column: usize) -> bool {
    while scan.column < column {
        if scan.spaces_remaining > 0 {
            scan.spaces_remaining -= 1;
            scan.column += 1;
            continue;
        }
        match scan.bytes.get(scan.ix) {
            Some(b' ') => {
                scan.ix += 1;
                scan.column += 1;
            }
            Some(b'\t') => {
                let spaces = 4 - (scan.ix - scan.tab_start) % 4;
                scan.ix += 1;
                scan.tab_start = scan.ix;
                scan.column += 1;
                scan.spaces_remaining = spaces - 1;
            }
            _ => return false,
        }
    }
    true
}

/// Strip the container `chain` from `line` (`scan_containers` semantics):
/// `None` when the line is not inside the chain, otherwise the cursor at
/// the container strip point.
fn chain_cursor<'a>(line: &'a str, chain: &[ChainStep]) -> Option<LineScan<'a>> {
    let mut scan = LineScan::new(line);
    for step in chain {
        match step {
            ChainStep::Quote => {
                let _ = scan.scan_space(3);
                if !scan.scan_blockquote_marker() {
                    return None;
                }
            }
            ChainStep::Item { column } => {
                if !consume_to_column(&mut scan, *column) && !scan.is_at_eol() {
                    return None;
                }
            }
        }
    }
    Some(scan)
}

/// The absolute column of the closing fence on `line` — or `None` when
/// `line` does not close a `fence_char` × `fence_len` fence for a block
/// inside `chain`.
///
/// `CommonMark` §4.5 + §2: after the container chain is
/// stripped, the fence may carry FEWER THAN FOUR columns of indentation
/// (the ≥4-column case is an indented-code line, not a closer); the chain
/// padding is stripped by column with pulldown's tab arithmetic, so a
/// `>\t` marker consumes one column of its tab and its remainder counts
/// toward the closer's indent. The opener's own fence column does not bound
/// the closer.
fn closing_fence_column(
    line: &str,
    fence_char: char,
    fence_len: usize,
    chain: &[ChainStep],
) -> Option<usize> {
    let mut scan = chain_cursor(line, chain)?;
    if scan.scan_space(4) {
        return None;
    }
    let column = scan.column;
    let fence_byte = fence_char as u8;
    let mut run = 0;
    while scan.scan_ch(fence_byte) {
        run += 1;
    }
    if run < fence_len {
        return None;
    }
    while scan.scan_ch(b' ') || scan.scan_ch(b'\t') {}
    scan.is_at_eol().then_some(column)
}

/// The number of characters in the list marker at the start of `rest`
/// (a bullet, or digits plus `.`/`)`), when there is one.
fn list_marker_len(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    match bytes.first()? {
        b'-' | b'+' | b'*' => Some(1),
        b'0'..=b'9' => {
            let digits = bytes
                .iter()
                .take(10)
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            matches!(bytes.get(digits), Some(b'.' | b')')).then_some(digits + 1)
        }
        _ => None,
    }
}

/// The largest char boundary at or before `offset` — a local
/// `floor_char_boundary` (the std method is unstable; pulldown's item-start
/// offsets are byte arithmetic that can land mid-char when tab columns are
/// wider than their bytes).
fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The byte offset of the list marker for an item whose pulldown start
/// offset is `item_start`. Pulldown stores an item's start as
/// `container_start - outer_indent` (bytes minus columns), so with tab
/// indentation it can sit up to four bytes before the marker — and, when
/// the preceding line ends in a multi-byte character, at a non-char
/// boundary. Walk char boundaries only and keep the last marker-like byte
/// that is followed by whitespace or a line end and preceded only by
/// whitespace on its own line.
fn locate_item_marker(doc: &str, item_start: usize) -> usize {
    let bytes = doc.as_bytes();
    let mut marker = floor_char_boundary(doc, item_start);
    let end = (item_start + 4).min(bytes.len());
    let mut offset = marker;
    while offset <= end {
        if !doc.is_char_boundary(offset) {
            offset += 1;
            continue;
        }
        let rest = &doc[offset..];
        let Some(marker_len) = list_marker_len(rest) else {
            offset += 1;
            continue;
        };
        let followed_by_break = matches!(
            rest.as_bytes().get(marker_len),
            None | Some(b' ' | b'\t' | b'\r' | b'\n')
        );
        let line_start = doc[..offset].rfind('\n').map_or(0, |i| i + 1);
        let preceded_by_indent = doc[line_start..offset]
            .bytes()
            .all(|byte| byte == b' ' || byte == b'\t');
        if followed_by_break && preceded_by_indent {
            marker = offset;
        }
        offset += 1;
    }
    marker
}

/// Whether only spaces or tabs remain before the line end
/// (pulldown's `scan_blank_line`).
fn rest_is_blank(scan: &LineScan<'_>) -> bool {
    let spaces = scan.bytes[scan.ix..]
        .iter()
        .take_while(|&&byte| byte == b' ' || byte == b'\t')
        .count();
    matches!(scan.bytes.get(scan.ix + spaces), None | Some(b'\n' | b'\r'))
}

/// The absolute column at which a list item's content starts on `line`,
/// with its marker at `marker_offset` and its parent containers in `chain`.
///
/// This runs pulldown's own marker scan on the raw line
/// (`scan_list_marker_with_indent` + `finish_list_marker`): the parent
/// chain and the outer whitespace are consumed first, then the marker plus
/// its mandatory one-column space and the post-marker indent — all in the
/// SAME [`LineScan`], so a tab immediately after the marker is measured at
/// its true byte offset (`4 - (ix - tab_start) % 4`) instead of a re-based
/// width of four. A fourth post-marker column is not part of
/// the indent (pulldown restores the cursor and keeps the base indent), and
/// a blank rest of the line keeps the base indent too.
fn item_content_column_on(line: &str, marker_offset: usize, chain: &[ChainStep]) -> usize {
    let mut scan = chain_cursor(line, chain).unwrap_or_else(|| LineScan::new(line));
    let parent_column = scan.column;
    let outer = scan.scan_space_upto(4);
    let marker_offset = marker_offset.min(line.len());
    let rest = &line[marker_offset..];
    let marker_len = list_marker_len(rest).unwrap_or(1);
    let base = parent_column + outer + marker_len + 1;
    if scan.ix != marker_offset {
        return base;
    }
    scan.skip_bytes(marker_len);
    // The marker must be followed by a space column or the end of the line
    // (`scan_list_marker_with_indent` only opens items whose marker is).
    if !scan.scan_space(1) && !scan.is_at_eol() {
        return base;
    }
    if rest_is_blank(&scan) {
        return base;
    }
    let post = scan.scan_space_upto(4);
    if post == 4 { base } else { base + post }
}

/// The absolute column at which a list item's content starts. A
/// continuation line inside the item must reach this column
/// (`ListItem(indent)` re-based absolutely).
fn item_content_column(doc: &str, item_start: usize, chain: &[ChainStep]) -> usize {
    let marker_start = locate_item_marker(doc, item_start);
    let line_start = doc[..marker_start].rfind('\n').map_or(0, |i| i + 1);
    let line = &doc[line_start..];
    item_content_column_on(line, marker_start - line_start, chain)
}

/// The blockquote container depth of the block whose opening fence starts
/// at `fence_start`: the number of `>` markers in the opener line's
/// [`container_prefix`] (`CommonMark` §5.1).
fn blockquote_depth(doc: &str, fence_start: usize) -> usize {
    container_prefix(doc, fence_start)
        .bytes()
        .filter(|&b| b == b'>')
        .count()
}

/// Prefix every content line of `content` with `prefix`, preserving line
/// endings (`\r` kept verbatim). With an empty `prefix` this is the
/// identity on `content`. The caller owns the trailing-newline shift (a
/// final non-newline-terminated line stays unterminated here).
fn prefix_content_lines(content: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return content.to_string();
    }
    content
        .split_inclusive('\n')
        .map(|segment| match segment.strip_suffix('\n') {
            Some(line) => {
                let mut out = String::with_capacity(prefix.len() + line.len() + 1);
                out.push_str(prefix);
                out.push_str(line);
                out.push('\n');
                out
            }
            None => format!("{prefix}{segment}"),
        })
        .collect()
}

/// Strip `depth` blockquote marker levels from the start of `line`
/// (`CommonMark` §5.1): each level is a `>` optionally followed by one space
/// or tab, optionally preceded by indentation that is *preserved* (so
/// list-item indentation stays). Marking stops at the first `>` that is not
/// preceded only by whitespace — a line whose content itself begins with a
/// marker one level deeper (e.g. `` `> git log` `` at depth 1) keeps it.
fn strip_blockquote_markers(line: &str, depth: usize) -> Cow<'_, str> {
    if depth == 0 {
        return Cow::Borrowed(line);
    }
    let mut out = String::new();
    let mut rest = line;
    let mut stripped_any = false;
    for _ in 0..depth {
        let Some(at) = rest
            .find('>')
            .filter(|&at| rest[..at].bytes().all(|b| b == b' ' || b == b'\t'))
        else {
            break;
        };
        stripped_any = true;
        out.push_str(&rest[..at]);
        let after_gt = at + 1;
        let end = if matches!(rest.as_bytes().get(after_gt), Some(b' ' | b'\t')) {
            after_gt + 1
        } else {
            after_gt
        };
        rest = &rest[end..];
    }
    if stripped_any {
        out.push_str(rest);
        Cow::Owned(out)
    } else {
        Cow::Borrowed(line)
    }
}

/// The opening fence of a block: `(character, length)`.
fn fence_run(block_text: &str) -> Option<(char, usize)> {
    let line = block_text.trim_start_matches([' ', '\t']);
    let mut chars = line.chars();
    let fence_char = chars.next()?;
    if fence_char != '`' && fence_char != '~' {
        return None;
    }
    let mut len = 1;
    while chars.next() == Some(fence_char) {
        len += 1;
    }
    (len >= 3).then_some((fence_char, len))
}

/// The first content line (1-based) and its fence column that would close a
/// `fence_char` × `fence_len` fence once the line is emitted inside the
/// target's container, if any.
///
/// This is the add/edit content guard: `chain` is the
/// target block's container chain and `prefix` the raw opener prefix the op
/// re-prefixes a supplied content line with (empty for a raw lang-only line
/// or a column-0 target). The guard applies the SAME container-relative
/// rule as [`closing_fence_column`] to the simulated emitted line
/// (`prefix` + the caller's line), so a line that would close the block
/// after re-prefixing is rejected and a line outside the container's
/// three-column allowance stays allowed — including the `>\t` remainder
/// case, which needs the target's real chain.
fn fence_closing_line(
    content: &str,
    fence_char: char,
    fence_len: usize,
    prefix: &str,
    chain: &[ChainStep],
) -> Option<(usize, usize)> {
    content.lines().enumerate().find_map(|(i, line)| {
        let emitted = format!("{prefix}{line}");
        closing_fence_column(&emitted, fence_char, fence_len, chain).map(|column| (i + 1, column))
    })
}

/// Resolve the final language: an explicit language wins; otherwise a
/// heuristic suggestion from the content; otherwise the caller's default
/// is `text`.
fn resolve_lang(lang: Option<&str>, content: &str) -> (String, bool, Option<String>) {
    match lang {
        Some(lang) => (lang.to_string(), false, None),
        None => match suggest_lang(content) {
            Some(suggested) => (suggested.to_string(), true, Some(suggested.to_string())),
            None => ("text".to_string(), false, None),
        },
    }
}

/// Validate a resolved language against the curated list.
fn validate_lang(lang: &str) -> Result<(), CodeBlockError> {
    if is_valid_lang(lang) {
        Ok(())
    } else {
        Err(CodeBlockError::InvalidLang {
            lang: lang.to_string(),
            valid: CODEBLOCK_LANGS.join(", "),
        })
    }
}

/// Render a ` ```lang `-fenced block with the content on its own lines.
fn render_block(lang: &str, content: &str) -> String {
    render_block_in_container(lang, content, "")
}

/// Render a ` ```lang `-fenced block inside a blockquote container: the
/// opening fence, every content line, and the closing fence all carry
/// `prefix` (the `>` marker chain of the target), so the emitted block is
/// a complete quoted block (`CommonMark` §5.1). With an empty `prefix`
/// this is [`render_block`].
fn render_block_in_container(lang: &str, content: &str, prefix: &str) -> String {
    let mut out = String::new();
    out.push_str(prefix);
    out.push_str("```");
    out.push_str(lang);
    out.push('\n');
    if !content.is_empty() {
        out.push_str(&prefix_content_lines(content, prefix));
        if !content.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(prefix);
    out.push_str("```\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_char_boundary_never_returns_a_mid_char_offset() {
        let text = "a✅b"; // ✅ occupies bytes 1..4
        assert_eq!(floor_char_boundary(text, 0), 0);
        assert_eq!(floor_char_boundary(text, 1), 1);
        assert_eq!(floor_char_boundary(text, 2), 1);
        assert_eq!(floor_char_boundary(text, 3), 1);
        assert_eq!(floor_char_boundary(text, 4), 4);
        assert_eq!(floor_char_boundary(text, 5), 5);
        assert_eq!(floor_char_boundary(text, 99), 5);
        assert_eq!(floor_char_boundary("", 3), 0);
    }

    #[test]
    fn locate_item_marker_walks_char_boundaries() {
        // The marker window may contain multi-byte characters.
        assert_eq!(locate_item_marker("- ✅ item", 0), 0);
        assert_eq!(locate_item_marker("- é item", 0), 0);
        assert_eq!(locate_item_marker("- 漢 item", 0), 0);
        assert_eq!(locate_item_marker("- a✅b", 0), 0);
        // A tab-indented marker whose pulldown start offset sits on the
        // previous line's newline.
        assert_eq!(locate_item_marker("- a\n\t- b", 3), 5);
    }

    #[test]
    fn item_content_column_matches_pulldown_tab_arithmetic() {
        // (line, marker offset, expected content column). Tab widths are
        // pulldown's byte-offset arithmetic: a tab at byte `ix` contributes
        // `4 - (ix - tab_start) % 4` columns, and the mandatory post-marker
        // space plus the post indent are consumed by the same scan.
        let cases: &[(&str, usize, usize)] = &[
            ("- a", 0, 2),
            ("+ a", 0, 2),
            ("-  a", 0, 3),
            ("-   a", 0, 4),
            // Tab at byte 1: width 3 → mandatory 1 + remainder 2.
            ("-\ta", 0, 4),
            ("+\ta", 0, 4),
            ("*\ta", 0, 4),
            ("-\t a", 0, 5),
            // Remainder plus spaces reaching four columns: pulldown restores
            // the cursor and keeps the base indent.
            ("-\t  a", 0, 2),
            ("-\t   a", 0, 2),
            ("-\t\ta", 0, 2),
            // Ordered markers: the tab byte offset shifts with the digits.
            ("1.\ta", 0, 4),
            ("10.\ta", 0, 4),
            ("1. a", 0, 3),
            ("10. a", 0, 4),
            // Space then tab: the tab at byte 2 has width 2.
            ("- \ta", 0, 4),
            // A blank item keeps the base indent.
            ("-", 0, 2),
            ("- ", 0, 2),
            ("-\t", 0, 2),
        ];
        for (line, offset, expected) in cases {
            assert_eq!(
                item_content_column_on(line, *offset, &[]),
                *expected,
                "line {line:?}"
            );
        }
    }

    #[test]
    fn item_content_column_replays_the_parent_chain() {
        // Nested tab-indented item: the parent item consumes two of the
        // first tab's four columns (remainder two), the child marker sits at
        // column 4, and the child's tab (byte offset 2, tab_start 1) is
        // three columns wide → content column 8.
        let chain = [ChainStep::Item { column: 2 }];
        assert_eq!(item_content_column_on("\t-\ta", 1, &chain), 8);
    }
}
