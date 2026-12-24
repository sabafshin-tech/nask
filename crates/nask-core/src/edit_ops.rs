// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Structured markdown edit operations: section, table, and element
//! mutations on a body string.
//!
//! All ops are pure functions (`&str` in, `String` or [`ParseError`] out)
//! so both the CLI and the MCP server can call them without I/O.
//!
//! # Guarantees
//!
//! - **Output re-parses.** Every op that returns `Ok` validates its output
//!   with [`crate::parse::Document::parse`]; a document that would fail to parse is
//!   reported as [`ParseError::EditFailed`], never returned.
//! - **Byte stability.** No-op invocations — moving a section after itself,
//!   inserting a row identical to the last row, inserting a column whose
//!   header already exists — return the input byte-for-byte.
//! - **Loud errors.** Failures are [`ParseError::SectionNotFound`],
//!   [`ParseError::TableNotFound`] or [`ParseError::EditFailed`] and always
//!   name the operation and the failing path/table.
//!
//! # Section ops
//!
//! Sections are addressed by heading path (see [`crate::parse::section_by_path`]).
//! [`section_add`] inserts a new section (heading + content) after an
//! existing section — deriving the new heading level as parent + 1, and
//! erroring loudly when the path resolves to nothing — or at the end of
//! the document as a level-1 section. [`section_move`] relocates
//! a section with all its children; [`section_delete`] removes one. All
//! splices keep line boundaries intact so no paragraph or heading merges
//! with a neighbor.
//!
//! # Table ops
//!
//! [`table_rows`] parses the first GFM table in a section. Inserts
//! re-render the whole table in the compact shape: every
//! cell trimmed with one space each side, never width-padded — the
//! target shape of the MD060 compact lint rule, which nask lint enables
//! by default. The delimiter row keeps its `---` style (any alignment
//! colons are preserved) with the dash run clamped to exactly three —
//! never width-padded. [`normalize_table_delimiters`]
//! normalizes over-long delimiter cells (more than three hyphens) to
//! `---` across a whole body — the doc-write normalization pass.
//!
//! # Element ops
//!
//! [`list_item_add`], [`callout_add`], [`code_block_add`] and
//! [`wikilink_add`] append block elements at the end of the section named
//! by the path, always separated from the surrounding content by blank
//! lines: one before the element and, when content follows
//! the insertion point, one after — a heading, fence, list, or table
//! directly against the element would lose its blank-line separation
//! (MD022/MD031/MD032/MD058). The insertion point is clamped to the
//! canonical `## History` / `## Comments` tail: a section's
//! range includes its tail children, so the ops land before the tail,
//! never inside or after it.
//!
//! # Link ops
//!
//! [`link_add`], [`link_edit`], [`link_remove`], [`link_list`],
//! [`related_add`] and the wikilink siblings edit inline links within a
//! section. Written targets are validated at the call boundary against a
//! [`LinkTargets`] context (the vault's live node paths plus its
//! closed-archived and trashed issue ids): a markdown-link uri must be
//! an external `http(s)://` URL or a path that resolves to a live doc —
//! a vault-root-relative `docs/...` path or the canonical
//! source-relative form, which is what the write persists
//! ([`crate::link_form::emit`]); `issues/...` paths are rejected —
//! issue refs use the `[[PREFIX-xxxx]]` wikilink form; a wikilink
//! target must resolve with the graph's exact-then-stem semantics or as
//! a closed-archived issue id, refs to trashed issue ids error loudly,
//! and self-links are rejected.

use std::fmt::Write as _;

use crate::codeblock::CODEBLOCK_LANGS;
use crate::graph;
use crate::parse::{self, MarkdownLink, ParseError, Wikilink};

/// Where to place a section added by [`section_add`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionPosition {
    /// Immediately after the section named by the path (its whole range).
    /// Errors with [`ParseError::SectionNotFound`] when the path (including
    /// an empty path) matches nothing. The new heading level is the
    /// parent's level + 1 (1 at the document level).
    After,
    /// At the end of the document, as a level-1 section. The path is
    /// ignored.
    End,
}

/// Byte range and heading level of a section located by heading path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SectionRange {
    /// Byte offset of the heading line start.
    start: usize,
    /// Byte offset where the section ends (start of the next same-or-higher
    /// heading, or the end of the body).
    end: usize,
    /// Heading level, `1` (h1) to `6` (h6).
    level: u8,
}

/// Locate a section by heading path, walking the heading tree built by
/// [`crate::parse::headings`]. Titles match exactly, first match wins.
///
/// Tolerant addressing: the strict root-anchored walk runs
/// first, then a leading title-segment strip, then doc-root-relative
/// resolution from the first heading's children — identical semantics
/// to [`crate::parse::section_by_path`].
fn locate(body: &str, path: &[&str]) -> Option<SectionRange> {
    let roots = parse::headings(body);
    // 1. Strict: the canonical root-anchored walk.
    let found = walk_with_level(roots.clone(), path)
        .or_else(|| {
            // 2. Title-prefix strip: `["<Title>", ...]` where the title
            //    names the first heading (which may be a sibling-root
            //    shape).
            let (first, (lead, rest)) = roots.first().zip(path.split_first())?;
            (*lead == first.title.as_str())
                .then(|| walk_with_level(parse::headings(body), rest))
                .flatten()
        })
        .or_else(|| {
            // 3. Doc-root-relative: the path resolves from the first
            //    heading's children.
            roots
                .first()
                .and_then(|first| walk_with_level(first.children.clone(), path))
        });
    found.map(|range| SectionRange {
        // A section's computed end can land at the inner
        // heading of a folded managed tail block — inside its
        // `<details>` span. Clamp to the block start so no section
        // splice (delete, move, insert-after) can split the fold.
        end: crate::fold::clamp_section_end_to_folded_block(body, range.start, range.end),
        ..range
    })
}

/// Walk `path` down `sections`, consuming the tree: exact title matches,
/// descending into children. Returns the matched range with its level.
fn walk_with_level(sections: Vec<parse::Heading>, path: &[&str]) -> Option<SectionRange> {
    let mut sections = sections;
    let mut found = None;
    for segment in path {
        let index = sections
            .iter()
            .position(|heading| heading.title == *segment)?;
        let heading = sections.remove(index);
        found = Some(SectionRange {
            start: heading.start,
            end: heading.end,
            level: heading.level,
        });
        sections = heading.children;
    }
    found
}

/// The real first-segment-addressable sections of a body:
/// the tree roots plus the first heading's children — deduplicated,
/// document order, capped so the error stays actionable.
const ADDRESSABLE_MAX_LISTED: usize = 12;

fn addressable_sections(body: &str) -> String {
    let roots = parse::headings(body);
    let mut names: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_string());
        }
    };
    for root in &roots {
        push(&root.title);
    }
    if let Some(first) = roots.first() {
        for child in &first.children {
            push(&child.title);
        }
    }
    let listed: Vec<String> = names.iter().take(ADDRESSABLE_MAX_LISTED).cloned().collect();
    let mut rendered = listed.join(", ");
    if names.len() > ADDRESSABLE_MAX_LISTED {
        rendered.push_str(", …");
    }
    rendered
}

/// Locate a section or return a loud [`ParseError::SectionNotFound`]
/// naming the addressable sections (roots plus the first heading's
/// children, so
/// Related/History/Comments appear on template docs). An empty path is
/// rejected with [`ParseError::EmptySectionPath`] — the unusable
/// default never renders as `section not found: []`.
fn require_section(body: &str, path: &[&str]) -> Result<SectionRange, ParseError> {
    if path.is_empty() {
        return Err(ParseError::EmptySectionPath(addressable_sections(body)));
    }
    locate(body, path).ok_or_else(|| ParseError::SectionNotFound {
        path: format!("{path:?}"),
        root_hint: format!(" (addressable sections: {})", addressable_sections(body)),
    })
}

/// Insert `block` at byte `at` in `body`, keeping clean line boundaries
/// on both sides. `block` must end with a newline.
///
/// With `blank` the block gets a full blank line before it; otherwise a
/// single newline is added only when the prefix does not already end
/// with one. An empty prefix (insertion at byte 0) gets no separator at
/// all.
///
/// When content follows the insertion point, the block gets a blank
/// line after it too: a heading, fence, list, or table
/// directly after the block would otherwise lose its blank-line
/// separation (MD022/MD031/MD032/MD058). A block that already ends
/// with a blank line (`\n\n`) gets no extra one.
fn insert_block(body: &str, at: usize, block: &str, blank: bool) -> String {
    let prefix = &body[..at];
    let separator = if prefix.is_empty() {
        ""
    } else if blank {
        if prefix.ends_with("\n\n") {
            ""
        } else if prefix.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        }
    } else if prefix.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let suffix = &body[at..];
    let mut out = String::with_capacity(body.len() + block.len() + 2);
    out.push_str(prefix);
    out.push_str(separator);
    out.push_str(block);
    if !suffix.is_empty() && !suffix.starts_with('\n') && !block.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(suffix);
    out
}

/// Append `chunk` to `out`, keeping the boundary on a fresh line: a single
/// newline is added when neither side provides one, and blank lines never
/// stack past one at the boundary.
fn splice_line(out: &mut String, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with('\n') && !chunk.starts_with('\n') {
        out.push('\n');
    }
    let mut chunk = chunk;
    if out.ends_with("\n\n") {
        while chunk.starts_with('\n') && out.ends_with("\n\n") {
            chunk = &chunk[1..];
            if chunk.is_empty() {
                return;
            }
        }
    }
    out.push_str(chunk);
}

/// Validate the output of a mutating op: it must re-parse as a document.
/// This is the "parse → mutate → serialize → validate" closing step.
fn validate_output(op: &'static str, output: String) -> Result<String, ParseError> {
    parse::Document::parse(&output).map_err(|error| ParseError::EditFailed {
        op,
        message: format!("output failed to re-parse: {error}"),
    })?;
    Ok(output)
}

/// Ensure `text` ends with exactly one trailing newline.
fn ensure_trailing_newline(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

/// Ensure the block's FIRST heading has a blank line below it (MD022),
/// however the caller wrote the content: heading line, then blank, then
/// the remainder (leading blank lines collapsed). A heading-only block
/// stays a lone heading line. Byte-identical when the blank line is
/// already there.
fn canonical_section_block(block: &str) -> String {
    let Some((heading, rest)) = block.split_once('\n') else {
        return block.to_string();
    };
    let rest = rest.trim_start_matches('\n');
    if rest.is_empty() {
        if heading.is_empty() {
            block.to_string()
        } else {
            format!("{heading}\n")
        }
    } else {
        format!("{heading}\n\n{rest}")
    }
}

/// Clamp an insertion point to the canonical tail: no
/// content may land at or after `## History` / `## Comments` — the tail
/// stays the last section. The root section's range includes its tail
/// children, so element ops targeting it would otherwise append into or
/// after the tail. Returns `end`, or the tail heading start when it
/// comes first — the same policy [`section_add`] and
/// [`crate::details::details_add`] apply.
fn tail_clamped_end(body: &str, end: usize, span: SpanOwnership) -> usize {
    if span == SpanOwnership::Unowned {
        return end;
    }
    parse::flat_headings(body)
        .into_iter()
        .find(|heading| {
            heading.level >= 2 && matches!(heading.title.as_str(), "History" | "Comments")
        })
        .map_or(end, |tail| end.min(tail.start))
}

/// The refusal for a mutating op whose target path lies inside the managed
/// `## Comments` span: the span is a tool-owned comment thread with its own
/// element model, and a generic section write must neither join nor split
/// it.
fn span_door_message(path: &[&str]) -> String {
    format!(
        "cannot write into the managed `## Comments` span: {path:?} is inside it.\n\
         The span is a tool-owned comment thread — element ids, attribution lines, \
         reply tree, verbatim bodies — and is not part of the document section model; \
         comment content is written through the `comments` tool alone: op `update` \
         replaces a comment body (fetch it first with op `show`)."
    )
}

/// The refusal for an address-resolution path (read views, section/slice
/// paths) that lies inside the managed `## Comments` span: the same door,
/// with the read form of its channel — op `show` fetches a comment.
fn span_address_message(path: &[&str]) -> String {
    format!(
        "cannot address the managed `## Comments` span: {path:?} is inside it.\n\
         The span is a tool-owned comment thread — element ids, attribution lines, \
         reply tree, verbatim bodies — and is not part of the document section model; \
         read a comment through the `comments` tool: op `show` with comment_id."
    )
}

/// Whether a proper prefix of `path` names the managed `## Comments`
/// heading and resolves to it — the path continues into the span.
fn continues_into_comments_span(body: &str, path: &[&str], span_start: usize) -> bool {
    path.iter().enumerate().any(|(index, segment)| {
        index + 1 < path.len()
            && segment.eq_ignore_ascii_case("Comments")
            && locate(body, &path[..=index]).is_some_and(|range| range.start == span_start)
    })
}

/// The span-door refusal message for a mutating op whose target path names
/// the managed `## Comments` heading and continues into it — a nonexistent
/// element id included — or resolves into the span (the span heading itself
/// included: on a write it is the span). `None` when the path is outside
/// the span, or when the target kind owns no managed span at all
/// ([`SpanOwnership::Unowned`]).
pub(crate) fn span_write_refusal(body: &str, path: &[&str], span: SpanOwnership) -> Option<String> {
    if span == SpanOwnership::Unowned {
        return None;
    }
    let (span_start, span_end) = crate::comment::comments_span(body)?;
    let continues = continues_into_comments_span(body, path, span_start);
    let resolves_inside =
        locate(body, path).is_some_and(|range| range.start >= span_start && range.start < span_end);
    (continues || resolves_inside).then(|| span_door_message(path))
}

/// Whether an address-resolution read runs over a target kind that can
/// own the managed `## Comments` span. The span is a managed-entity
/// concept — docs, live issues, and archived records own one; plain
/// Markdown carries no managed content, so a user section named
/// `Comments` there is ordinary text and stays addressable (the address
/// door has no subject on that kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanOwnership {
    /// The target kind owns managed spans: the address door applies.
    Managed,
    /// The target kind owns no managed content: the door is skipped.
    Unowned,
}

impl SpanOwnership {
    /// The span ownership of a target's protection context: a context
    /// that owns managed sections owns the `## Comments` span; a context
    /// that owns none — plain Markdown and any register entry — has no
    /// managed span, so its authored sections stay addressable and
    /// writable. Every span-door and tail-clamp caller derives its answer
    /// here, so the registration fact cannot be lost between seams.
    #[must_use]
    pub const fn for_context(context: crate::target::ProtectionContext) -> Self {
        if context.owns_managed_sections() {
            Self::Managed
        } else {
            Self::Unowned
        }
    }
}

/// The span-door refusal message for an address-resolution path that names
/// the managed `## Comments` heading and continues into it, or resolves
/// strictly below it. Reads of the span heading itself stay served, so the
/// heading-only path never refuses here. `None` when the target kind owns
/// no managed span at all ([`SpanOwnership::Unowned`]).
pub(crate) fn span_address_refusal(
    body: &str,
    path: &[&str],
    span: SpanOwnership,
) -> Option<String> {
    if span == SpanOwnership::Unowned {
        return None;
    }
    let (span_start, span_end) = crate::comment::comments_span(body)?;
    let continues = continues_into_comments_span(body, path, span_start);
    let resolves_below =
        locate(body, path).is_some_and(|range| range.start > span_start && range.start < span_end);
    (continues || resolves_below).then(|| span_address_message(path))
}

/// Refuse a mutating typed op whose target path resolves into the managed
/// `## Comments` span. Fires for any path that names the span heading and
/// continues — a nonexistent element id included — and for any path whose
/// resolved section starts inside the span. Reads keep their own path and
/// stay served; only the mutating seam is guarded. The typed (element) ops
/// apply to managed kinds only, so the door stays armed here. The clamp
/// [`tail_clamped_end`] is for content sections whose range includes the
/// tail children, never for a target inside the tail.
fn reject_span_target(
    body: &str,
    path: &[&str],
    op: &'static str,
    span: SpanOwnership,
) -> Result<(), ParseError> {
    if let Some(message) = span_write_refusal(body, path, span) {
        return Err(ParseError::EditFailed { op, message });
    }
    Ok(())
}

/// Refuse an address-resolution path that reaches into the managed
/// `## Comments` span (the read form of the span door). Used by the
/// section/table scanners; the slice resolver applies the same check over
/// the target's text. Skipped entirely for a target kind that owns no
/// managed span ([`SpanOwnership::Unowned`]).
pub(crate) fn reject_span_address(
    body: &str,
    path: &[&str],
    span: SpanOwnership,
) -> Result<(), ParseError> {
    if let Some(message) = span_address_refusal(body, path, span) {
        return Err(ParseError::EditFailed {
            op: "read",
            message,
        });
    }
    Ok(())
}

/// [`tail_clamped_end`] with a loud refusal when the clamp would invert the
/// section range: the target lies after the managed History/Comments tail,
/// and a silent clamp would relocate the write into an unrelated place.
fn tail_clamped_end_checked(
    body: &str,
    section: &SectionRange,
    path: &[&str],
    op: &'static str,
    span: SpanOwnership,
) -> Result<usize, ParseError> {
    let end = tail_clamped_end(body, section.end, span);
    if end < section.start {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "cannot write to section {path:?}: it lies after the managed \
                 History/Comments tail, which must stay the last section"
            ),
        });
    }
    Ok(end)
}

/// Insert a pre-rendered block at the end of the section named by
/// `section_path`: the section range is resolved with
/// [`require_section`], the insertion point is clamped against the
/// managed History/Comments tail (the same policy `callout_add` and the
/// section ops apply), and the block is spliced on clean line
/// boundaries. Returns the new text and the byte offset the block
/// landed at, so the caller can report the new block's document-order
/// index.
///
/// # Errors
///
/// [`ParseError::EmptySectionPath`] / [`ParseError::SectionNotFound`]
/// when the path does not resolve; [`ParseError::EditFailed`] when the
/// output fails to re-parse.
pub(crate) fn insert_block_into_section(
    body: &str,
    section_path: &[&str],
    block: &str,
    span: SpanOwnership,
) -> Result<(String, usize), ParseError> {
    reject_span_target(body, section_path, "insert_block_into_section", span)?;
    let section = require_section(body, section_path)?;
    let at = tail_clamped_end_checked(
        body,
        &section,
        section_path,
        "insert_block_into_section",
        span,
    )?;
    let text = insert_block(body, at, block, true);
    let text = validate_output("insert_block_into_section", text)?;
    Ok((text, at))
}

// ---------------------------------------------------------------------------
// Section ops
// ---------------------------------------------------------------------------

/// Read the markdown text of the section named by `path`, heading included.
///
/// # Errors
///
/// [`ParseError::SectionNotFound`] when `path` (including an empty path)
/// matches no section.
pub fn section_read(body: &str, path: &[&str], span: SpanOwnership) -> Result<String, ParseError> {
    // The default (empty) path targets the doc root — the
    // whole body content, from the first heading down.
    if path.is_empty() {
        return Ok(body.trim_start_matches('\n').to_string());
    }
    // A path continuing into the managed `## Comments` span is refused at
    // the boundary with the address door; the span heading itself stays
    // served, as one protected leaf. Target kinds that own no managed
    // span skip the door (`SpanOwnership::Unowned`).
    reject_span_address(body, path, span)?;
    let section = require_section(body, path)?;
    // The managed span heading's section runs to the shared span end —
    // the terminator heading, or the body end — never the truncating
    // heading-tree range a body heading line would compute. A plain
    // Markdown target owns no managed span; the scan would match the
    // user's `## Comments` heading and swallow every following sibling,
    // so the extension applies to managed kinds only.
    let end = if span == SpanOwnership::Managed {
        crate::comment::comments_span(body)
            .filter(|(span_start, _)| *span_start == section.start)
            .map_or(section.end, |(_, span_end)| span_end)
    } else {
        section.end
    };
    Ok(body[section.start..end].to_string())
}

/// Insert a new section after the section named by `path`, or at the end of
/// the document when `position` is [`SectionPosition::End`] (the path is
/// then ignored).
///
/// `content` must contain a heading; the level of its **first** heading is
/// normalized to the derived level and every other byte is preserved
/// verbatim.
///
/// Derived level + placement:
///
/// - `after`: the new section is a child of the target section
///   (`target level + 1`, capped at 6) and lands immediately after it.
///   Inserting after the canonical tail (`## History` / `## Comments`)
///   is rejected — the managed tail stays last.
/// - `end`: the new section is a **sibling of the last real section** —
///   its level equals the FINAL H2+ content heading in document order
///   (so `## Appendix` on a doc ending in `## Beta` stays `## Appendix`,
///   never a second `#` title), falling back to level 2 (title level + 1)
///   when the doc has no H2+ content section. It lands at the end of the
///   body, clamped **before** the managed `## History` / `## Comments`
///   tail (the tail stays the last section — the HISTORY lint rule).
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `position` is
///   [`SectionPosition::After`] and `path` (including an empty path)
///   matches no section.
/// - [`ParseError::EditFailed`] when `content` contains no heading or the
///   output would not re-parse.
pub fn section_add(
    body: &str,
    path: &[&str],
    content: &str,
    position: SectionPosition,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "section_add";
    let (raw_at, level) = match position {
        // `position: end` yields a SIBLING of the last real section —
        // the final H2+ content heading — so `## Appendix` on a doc
        // ending in `## Beta` stays `## Appendix` (normalizing it to
        // level 1 would turn `## Appendix` into `# Appendix`, a second
        // document title). With no H2+ section before the managed
        // tail (a bare title + History), the conventional content level 2
        // (`title level + 1`) is used.
        SectionPosition::End => {
            let last_level = parse::flat_headings(body)
                .into_iter()
                .rfind(|heading| {
                    heading.level >= 2
                        && (span == SpanOwnership::Unowned
                            || !matches!(heading.title.as_str(), "History" | "Comments"))
                })
                .map_or(2, |heading| heading.level);
            (body.len(), last_level)
        }
        SectionPosition::After => {
            // The span door fires before resolution: a path naming or
            // continuing into the managed `## Comments` span — the span
            // heading itself and nonexistent element ids included — is
            // refused here, never through the resolver's
            // `section not found` enumeration (which would even advertise
            // span-interior headings as addressable).
            reject_span_target(body, path, op, span)?;
            let section = require_section(body, path)?;
            // Inserting after the canonical tail section
            // itself (`## History` / `## Comments`) is rejected loudly —
            // clamping the insert to tail.start would land the new
            // section at a surprising level (the tail child's) under the
            // preceding section. The tail stays last; only inserts
            // BEFORE it are allowed.
            if span == SpanOwnership::Managed
                && let Some(title) = managed_tail_title(&section, path)
            {
                return Err(ParseError::EditFailed {
                    op,
                    message: format!(
                        "cannot insert after `{title}`: History and Comments must stay \
                         the last section"
                    ),
                });
            }
            (section.end, section.level.saturating_add(1))
        }
    };
    // Canonical tail order: no insertion may land at or
    // after `## History` / `## Comments` — the tail stays the last
    // section (the HISTORY lint rule would flag anything after it).
    // When the tail heading sits inside a folded managed
    // block, the clamp anchors at the block's `<details>` start — the
    // inner heading offset would drop the insert between `<summary>` and
    // the heading and split the block, which the write seam's
    // unfold/re-fold cycle then churns on every write.
    let at = if span == SpanOwnership::Unowned {
        raw_at
    } else {
        parse::flat_headings(body)
            .into_iter()
            .find(|heading| {
                heading.level >= 2 && matches!(heading.title.as_str(), "History" | "Comments")
            })
            .map_or(raw_at, |tail| {
                let anchor = crate::fold::enclosing_folded_block_start(body, tail.start)
                    .unwrap_or(tail.start);
                raw_at.min(anchor)
            })
    };
    let level = level.min(6);
    let heading =
        parse::headings(content)
            .into_iter()
            .next()
            .ok_or_else(|| ParseError::EditFailed {
                op,
                message: "content must contain a heading".to_string(),
            })?;
    let mut block = content.to_string();
    if heading.level != level {
        block.replace_range(
            heading.start..heading.start + heading.level as usize,
            &"#".repeat(level as usize),
        );
    }
    let block = ensure_trailing_newline(&block);
    // Canonicalize the block's own seam shape: the first
    // heading needs a blank line below it (MD022) however the caller
    // wrote the content — the element-op seam self-canonicalizes the
    // join seams it creates, exactly like the blank-line
    // separation `insert_block` applies above/below the block.
    let block = canonical_section_block(&block);
    // A section inserted mid-document must be separated from the
    // following heading by a blank line (MD022): the block's trailing
    // newline plus one more.
    let block = if at < body.len() {
        format!("{block}\n")
    } else {
        block
    };
    validate_output(op, insert_block(body, at, &block, true))
}

/// The managed-tail title a resolved section path names, when any: the
/// last path segment is `History`/`Comments` and the section sits at H2+
/// — the exact predicate [`section_add`] (after-branch) and
/// [`section_delete`] guard with, shared so [`section_move`]
/// mirrors it.
fn managed_tail_title<'a>(section: &SectionRange, path: &'a [&'a str]) -> Option<&'a str> {
    if section.level < 2 {
        return None;
    }
    match path.last().copied() {
        Some(title @ ("History" | "Comments")) => Some(title),
        _ => None,
    }
}

/// Move the section named by `from_path` (with all its children) so that it
/// follows the section named by `to_path`.
///
/// Moving a section after itself is a byte-stable no-op. Moving a child
/// section after one of its ancestors places it at the end of the
/// ancestor's section. Line boundaries at the splice points are
/// preserved, the moved heading gets a blank line above it (MD022), and
/// a document that ended with one newline keeps exactly one (MD047) —
/// the moved section's input trailing blank never trails at the end of
/// the document.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when either path matches nothing.
/// - [`ParseError::EditFailed`] when either path names the managed tail
///   (`History`/`Comments` at H2+ — the guard `section_add` and
///   `section_delete` apply, mirrored here: a move after
///   the tail would leave it non-last, and moving the tail itself would
///   displace it), when `to_path` names a section inside the section
///   being moved (the move would nest a section into itself), or when the
///   output would not re-parse.
pub fn section_move(
    body: &str,
    from_path: &[&str],
    to_path: &[&str],
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "section_move";
    // The span door fires before resolution (both endpoints): a path
    // naming or continuing into the managed `## Comments` span refuses
    // here, never through the resolver's `section not found`
    // enumeration.
    reject_span_target(body, from_path, op, span)?;
    reject_span_target(body, to_path, op, span)?;
    let from = require_section(body, from_path)?;
    let to = require_section(body, to_path)?;
    if from.start == to.start {
        return Ok(body.to_string());
    }
    // Reject a managed-tail target upfront with the typed
    // guard — the same predicate the sibling section ops apply
    // (the same guard), so both the bare/mid-document tail and the folded tail
    // fail loudly here instead of leaving History non-last (HISTORY
    // warning only) or tripping the fold-integrity gate post-hoc.
    if span == SpanOwnership::Managed
        && let Some(title) = managed_tail_title(&from, from_path)
    {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "cannot move section `{title}`: History and Comments must stay \
                 the last section"
            ),
        });
    }
    if span == SpanOwnership::Managed
        && let Some(title) = managed_tail_title(&to, to_path)
    {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "cannot move a section after `{title}`: History and Comments must stay \
                 the last section"
            ),
        });
    }
    if from.start < to.start && to.end <= from.end {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "cannot move section {from_path:?} after section {to_path:?}, which lies inside it"
            ),
        });
    }
    let section_text = &body[from.start..from.end];
    let mut out = String::with_capacity(body.len());
    if from.end <= to.start {
        // `from` lies entirely before `to` (or, when `to` is one of its
        // ancestors, `from` ends at `to`'s start): remove it, then splice
        // it back after `to`.
        out.push_str(&body[..from.start]);
        splice_line(&mut out, &body[from.end..to.end]);
        separate_section(&mut out);
        splice_line(&mut out, section_text);
        out.push_str(&body[to.end..]);
    } else if to.end <= from.start {
        // `from` lies entirely after `to`: splice it after `to`, then
        // remove it from its old position.
        out.push_str(&body[..to.end]);
        splice_line(&mut out, section_text);
        // A body that ends with a single newline (an issue body, or a
        // history-false doc) carries no trailing blank on its last
        // section: without this separator the heading that follows the
        // moved section would merge into its last line (MD022).
        separate_section(&mut out);
        splice_line(&mut out, &body[to.end..from.start]);
        out.push_str(&body[from.end..]);
    } else {
        // Overlapping ranges: one contains the other. `to` inside `from`
        // was rejected above, so this is a child (`from`) being moved to
        // the end of an ancestor (`to`)'s section: remove the child from
        // inside the ancestor's range, then re-append it at the range end.
        out.push_str(&body[..from.start]);
        splice_line(&mut out, &body[from.end..to.end]);
        separate_section(&mut out);
        splice_line(&mut out, section_text);
        out.push_str(&body[to.end..]);
    }
    // When the moved section lands at the end of the
    // document, its input trailing blank (which separated it from the
    // section that followed it) would leave a trailing blank line
    // (MD047). A document that ended with a single newline keeps one.
    if !body.ends_with("\n\n") {
        while out.ends_with("\n\n") {
            out.pop();
        }
    }
    validate_output(op, out)
}

/// Ensure `out` ends with exactly one blank line before the moved
/// section's heading is spliced in: the target section's
/// content may end with a single newline, and the moved heading must
/// not merge into it (MD022).
fn separate_section(out: &mut String) {
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

/// Remove the section named by `path`, heading included, with all its
/// children. Neighboring sections rejoin on clean line boundaries.
///
/// Deleting the canonical tail sections (`## History` / `## Comments`)
/// is rejected loudly — the same guard [`section_add`] applies
/// The canonical writer would otherwise re-create an
/// empty section, silently destroying the history log / comment thread.
///
/// # Errors
///
/// [`ParseError::SectionNotFound`] when `path` matches nothing;
/// [`ParseError::EditFailed`] when `path` names the canonical tail.
pub fn section_delete(
    body: &str,
    path: &[&str],
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "section_delete";
    // The span door fires before resolution: a path naming or continuing
    // into the managed `## Comments` span — the span heading itself and
    // nonexistent element ids included — refuses here, never through the
    // resolver's `section not found` enumeration.
    reject_span_target(body, path, op, span)?;
    let section = require_section(body, path)?;
    // Deleting the canonical tail sections silently
    // destroys the history log / comment thread — the writer re-creates
    // an empty section on the next write. Mirror `section_add`'s guard:
    // History and Comments must stay the last section. A context that
    // owns no managed section has no tail, so its authored headings are
    // ordinary sections the caller may remove.
    if span == SpanOwnership::Managed
        && let Some(title) = managed_tail_title(&section, path)
    {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "cannot delete section `{title}`: History and Comments must stay \
                 the last section (the history log and comment thread are tool-managed)"
            ),
        });
    }
    let mut out = String::with_capacity(body.len());
    out.push_str(&body[..section.start]);
    splice_line(&mut out, &body[section.end..]);
    validate_output(op, out)
}

// ---------------------------------------------------------------------------
// Table ops
// ---------------------------------------------------------------------------

/// A parsed GFM table with its byte range in the body.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Table {
    /// Byte offset of the header row line.
    start: usize,
    /// Byte offset just past the last row line (its trailing newline
    /// included when present).
    end: usize,
    /// Header cells (trimmed, escapes resolved).
    header: Vec<String>,
    /// Delimiter cells as written (e.g. `---`, `:---:`).
    delimiter: Vec<String>,
    /// Data rows (trimmed, escapes resolved).
    rows: Vec<Vec<String>>,
}

/// Find the first GFM table within `body[start..end]`: a header row
/// containing an unescaped `|`, followed by a delimiter row whose cells are
/// all dashes (optionally with alignment colons), followed by consecutive
/// row lines.
fn find_table(body: &str, start: usize, end: usize) -> Option<Table> {
    let mut chunks: Vec<(usize, &str)> = Vec::new();
    let mut cursor = start;
    for chunk in body[start..end].split_inclusive('\n') {
        chunks.push((cursor, chunk));
        cursor += chunk.len();
    }
    for i in 1..chunks.len() {
        let (header_offset, header_chunk) = chunks[i - 1];
        let (delimiter_offset, delimiter_chunk) = chunks[i];
        let header_line = header_chunk.trim_end_matches(['\n', '\r']);
        let delimiter_line = delimiter_chunk.trim_end_matches(['\n', '\r']);
        // A GFM table requires the delimiter row to have exactly as many
        // cells as the header; a count mismatch is malformed, not a table.
        if !is_table_row_line(header_line)
            || !is_delimiter_line(delimiter_line)
            || split_cells(header_line).len() != split_cells(delimiter_line).len()
        {
            continue;
        }
        let mut rows = Vec::new();
        let mut table_end = delimiter_offset + delimiter_chunk.len();
        for (offset, chunk) in &chunks[i + 1..] {
            let line = chunk.trim_end_matches(['\n', '\r']);
            if !is_table_row_line(line) {
                break;
            }
            rows.push(split_cells(line));
            table_end = offset + chunk.len();
        }
        return Some(Table {
            start: header_offset,
            end: table_end,
            header: split_cells(header_line),
            delimiter: split_cells(delimiter_line),
            rows,
        });
    }
    None
}

/// Whether a line can be a table row: it contains at least one `|`.
fn is_table_row_line(line: &str) -> bool {
    line.contains('|')
}

/// Whether a line is a table delimiter row: it contains a `|` and every
/// cell is a run of dashes, optionally framed by alignment colons.
fn is_delimiter_line(line: &str) -> bool {
    if !line.contains('|') {
        return false;
    }
    split_cells(line).iter().all(|cell| is_delimiter_cell(cell))
}

/// Whether a single cell looks like a delimiter cell (`---`, `:---`, `:---:`).
fn is_delimiter_cell(cell: &str) -> bool {
    let inner = cell.trim_matches(':');
    !inner.is_empty() && inner.chars().all(|c| c == '-')
}

/// Split a table line into cells: split on unescaped `|`, drop the empty
/// cells that the outer pipes produce, resolve `\|` escapes and trim.
fn split_cells(line: &str) -> Vec<String> {
    // List-indented tables carry leading whitespace before
    // the first pipe — trimming it here treats `  | a | b |` exactly
    // like `| a | b |`, so the outer-pipe artifacts align with the
    // original line's real pipe framing.
    let line = line.trim_start();
    let raw = split_unescaped_pipes(line);
    let mut cells: Vec<String> = raw
        .into_iter()
        .map(|cell| cell.replace("\\|", "|").trim().to_string())
        .collect();
    if line.starts_with('|') && cells.first().is_some_and(String::is_empty) {
        cells.remove(0);
    }
    if line.ends_with('|') && cells.last().is_some_and(String::is_empty) {
        cells.pop();
    }
    cells
}

/// Split on `|` bytes that are not escaped (preceded by an odd number of
/// backslashes).
fn split_unescaped_pipes(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut cells = Vec::new();
    let mut start = 0;
    for (i, byte) in bytes.iter().enumerate() {
        if *byte == b'|' && !parse::preceded_by_odd_backslashes(bytes, i) {
            cells.push(&line[start..i]);
            start = i + 1;
        }
    }
    cells.push(&line[start..]);
    cells
}

/// The canonical delimiter cell: alignment colons preserved, the middle
/// dash run clamped to exactly three (`---`, `:---`, `:---:`, `---:`).
/// The GFM delimiter never grows with the column width —
/// rumdl's compact formatter preserves over-long separators verbatim,
/// so nask generates and writes the canonical form itself.
fn normalize_delimiter_cell(cell: &str) -> String {
    let leading = cell.chars().take_while(|c| *c == ':').count();
    let trailing = cell.chars().rev().take_while(|c| *c == ':').count();
    format!("{}---{}", ":".repeat(leading), ":".repeat(trailing))
}

/// Whether a delimiter cell's dash run exceeds three hyphens (after
/// stripping alignment colons). Callers pass cells of a validated
/// delimiter line (every cell is a delimiter cell).
fn is_overlong_delimiter_cell(cell: &str) -> bool {
    cell.trim_matches(':').len() > 3
}

/// Render a table canonically: header, delimiter, then rows. Every cell
/// is trimmed and written with one space each side — the compact shape
/// the MD060 compact lint rule enforces, so nask's own
/// table output is MD060-clean. Cells are never width-padded. The
/// delimiter row is exactly `---` per cell (alignment colons preserved)
/// — never width-padded. `|` inside cells is escaped as
/// `\|` so the output re-parses.
fn render_table(header: &[String], delimiter: &[String], rows: &[Vec<String>]) -> String {
    let ncols = header.len();
    let mut all: Vec<Vec<&str>> = Vec::with_capacity(rows.len() + 1);
    all.push(header.iter().map(String::as_str).collect());
    for row in rows {
        all.push(
            (0..ncols)
                .map(|col| row.get(col).map_or("", String::as_str))
                .collect(),
        );
    }
    let mut out = String::new();
    for (index, row) in all.iter().enumerate() {
        let cells: Vec<String> = (0..ncols)
            .map(|col| row[col].trim().replace('|', "\\|"))
            .collect();
        let _ = writeln!(out, "| {} |", cells.join(" | "));
        if index == 0 {
            let delimiters: Vec<String> = (0..ncols)
                .map(|col| {
                    normalize_delimiter_cell(delimiter.get(col).map_or("---", String::as_str))
                })
                .collect();
            let _ = writeln!(out, "| {} |", delimiters.join(" | "));
        }
    }
    out
}

/// Byte ranges of delimiter-row lines in `body` (fenced and indented
/// code blocks, inline code spans, and HTML comments masked first, so
/// table-shaped code examples and commented-out tables are not tables),
/// per
/// [`find_table`]'s semantics: a line whose cells are all delimiter
/// cells directly below a table-row line, with matching cell counts.
/// The range excludes the line's trailing newline.
fn delimiter_line_ranges(body: &str) -> Vec<(usize, usize)> {
    let masked = parse::strip_html_comments(&parse::strip_code(body));
    let mut chunks: Vec<(usize, &str)> = Vec::new();
    let mut cursor = 0;
    for chunk in masked.split_inclusive('\n') {
        chunks.push((cursor, chunk));
        cursor += chunk.len();
    }
    let mut ranges = Vec::new();
    for pair in chunks.windows(2) {
        let (_, header_chunk) = pair[0];
        let (delimiter_offset, delimiter_chunk) = pair[1];
        let header_line = header_chunk.trim_end_matches(['\n', '\r']);
        let delimiter_line = delimiter_chunk.trim_end_matches(['\n', '\r']);
        if is_table_row_line(header_line)
            && is_delimiter_line(delimiter_line)
            && split_cells(header_line).len() == split_cells(delimiter_line).len()
        {
            // The chunk starts at the line's start (split_inclusive);
            // the trim only removed the trailing newline.
            let start = delimiter_offset;
            let end = delimiter_offset + delimiter_line.len();
            ranges.push((start, end));
        }
    }
    ranges
}

/// Locate every GFM table delimiter cell with more than three hyphens
/// (e.g. `|-----|`), outside fenced/indented code blocks and HTML
/// comments. Returns (1-based line, offending cell) pairs — the
/// TABLE-SEPARATOR lint's input. Alignment colons do not count toward
/// the three.
#[must_use]
pub fn overlong_table_delimiters(text: &str) -> Vec<(usize, String)> {
    let mut violations = Vec::new();
    for (start, end) in delimiter_line_ranges(text) {
        let line_no = text[..start].bytes().filter(|b| *b == b'\n').count() + 1;
        for cell in split_cells(&text[start..end]) {
            if is_overlong_delimiter_cell(&cell) {
                violations.push((line_no, cell));
            }
        }
    }
    violations
}

/// Rebuild a delimiter line with every over-long cell clamped to exactly
/// `---` (colons preserved), keeping the row's leading-whitespace and
/// outer-pipe shape (`|-----|` → `| --- |`, `--- | -----` → `--- | ---`).
fn normalize_delimiter_line(line: &str) -> String {
    let indent_len = line.len() - line.trim_start().len();
    let trimmed = &line[indent_len..];
    let starts_with_pipe = trimmed.starts_with('|');
    let ends_with_pipe = trimmed.trim_end().ends_with('|');
    let normalized: Vec<String> = split_cells(trimmed)
        .into_iter()
        .map(|cell| {
            if is_overlong_delimiter_cell(&cell) {
                normalize_delimiter_cell(&cell)
            } else {
                cell
            }
        })
        .collect();
    let joined = normalized.join(" | ");
    let body = match (starts_with_pipe, ends_with_pipe) {
        (true, true) => format!("| {joined} |"),
        (true, false) => format!("| {joined}"),
        (false, true) => format!("{joined} |"),
        (false, false) => joined,
    };
    format!("{}{body}", &line[..indent_len])
}

/// Normalize over-long GFM table delimiter cells in `body` to exactly
/// `---` (three hyphens, alignment colons preserved: `:---`, `:---:`,
/// `---:`). Runs on doc writes: rumdl's compact formatter
/// preserves over-long separators verbatim, so nask fixes them itself.
/// Returns the normalized body — byte-identical when no delimiter cell
/// was over-long. Fenced/indented code blocks and HTML comments are
/// left untouched.
#[must_use]
pub fn normalize_table_delimiters(body: &str) -> String {
    if !body.contains('|') {
        return body.to_string();
    }
    let ranges = delimiter_line_ranges(body);
    if ranges.is_empty() {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        let line = &body[start..end];
        if !split_cells(line)
            .iter()
            .any(|cell| is_overlong_delimiter_cell(cell))
        {
            continue;
        }
        out.push_str(&body[cursor..start]);
        out.push_str(&normalize_delimiter_line(line));
        cursor = end;
    }
    out.push_str(&body[cursor..]);
    out
}

/// Locate the first table inside the section named by `section_path`.
fn require_table(body: &str, section_path: &[&str]) -> Result<Table, ParseError> {
    let section = require_section(body, section_path)?;
    find_table(body, section.start, section.end).ok_or_else(|| ParseError::TableNotFound {
        section: format!("{section_path:?}"),
    })
}

/// Parse the cells of the first markdown table in the section.
///
/// Returns the header row followed by the data rows; the delimiter row is
/// not part of the result. Cells are trimmed and `\|` escapes are resolved.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::TableNotFound`] when the section contains no table.
pub fn table_rows(
    body: &str,
    section_path: &[&str],
    span: SpanOwnership,
) -> Result<Vec<Vec<String>>, ParseError> {
    // The read face of the table scanner takes the same span door as the
    // section scanner: a path reaching into the managed `## Comments`
    // span is refused at the boundary — except on target kinds that own
    // no managed span (`SpanOwnership::Unowned`).
    reject_span_address(body, section_path, span)?;
    let table = require_table(body, section_path)?;
    let mut rows = Vec::with_capacity(table.rows.len() + 1);
    rows.push(table.header);
    rows.extend(table.rows);
    Ok(rows)
}

/// Append a row to the first table in the section and re-render it.
///
/// The whole table is re-rendered in the compact shape (every cell
/// trimmed, one space each side — never width-padded); the delimiter
/// row keeps its exactly-`---` style. Appending a row
/// identical to the current last row is a byte-stable no-op.
///
/// # Errors
///
/// - [`ParseError::TableNotFound`] when the section has no table.
/// - [`ParseError::EditFailed`] when `row` has a different cell count than
///   the table's header, or the output would not re-parse.
pub fn table_insert_row(
    body: &str,
    section_path: &[&str],
    row: &[&str],
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "table_insert_row";
    reject_span_target(body, section_path, op, span)?;
    let table = require_table(body, section_path)?;
    let ncols = table.header.len();
    if row.len() != ncols {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "row has {n} cells but the table has {ncols} columns",
                n = row.len()
            ),
        });
    }
    let row: Vec<String> = row.iter().map(|cell| (*cell).to_string()).collect();
    if table.rows.last().is_some_and(|last| *last == row) {
        return Ok(body.to_string());
    }
    let mut rows = table.rows.clone();
    rows.push(row);
    let rendered = render_table(&table.header, &table.delimiter, &rows);
    let mut out = String::with_capacity(body.len() + rendered.len());
    out.push_str(&body[..table.start]);
    out.push_str(&rendered);
    out.push_str(&body[table.end..]);
    validate_output(op, out)
}

/// Append a column to the first table in the section and re-render it.
///
/// The header, delimiter and every data row gain a cell; the whole
/// table is re-rendered in the compact shape (every cell trimmed, one
/// space each side — never width-padded). `values` must supply exactly
/// one cell per data row. Inserting a column whose header already
/// exists is a byte-stable no-op.
///
/// # Errors
///
/// - [`ParseError::TableNotFound`] when the section has no table.
/// - [`ParseError::EditFailed`] when `values` has a different length than
///   the table has data rows, or the output would not re-parse.
pub fn table_insert_column(
    body: &str,
    section_path: &[&str],
    header: &str,
    values: &[&str],
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "table_insert_column";
    reject_span_target(body, section_path, op, span)?;
    let table = require_table(body, section_path)?;
    let header = header.trim();
    if table.header.iter().any(|cell| cell == header) {
        return Ok(body.to_string());
    }
    if values.len() != table.rows.len() {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "{n} values given but the table has {rows} data rows",
                n = values.len(),
                rows = table.rows.len()
            ),
        });
    }
    let mut header_cells = table.header.clone();
    header_cells.push(header.to_string());
    let mut rows = table.rows.clone();
    for (row, value) in rows.iter_mut().zip(values) {
        row.push((*value).to_string());
    }
    let rendered = render_table(&header_cells, &table.delimiter, &rows);
    let mut out = String::with_capacity(body.len() + rendered.len());
    out.push_str(&body[..table.start]);
    out.push_str(&rendered);
    out.push_str(&body[table.end..]);
    validate_output(op, out)
}

// ---------------------------------------------------------------------------
// Element ops
// ---------------------------------------------------------------------------

/// Whether `bullet` is a usable list marker: `-`, `*`, `+`, or a numbered
/// marker like `1.` / `1)`.
fn is_list_marker(bullet: &str) -> bool {
    if matches!(bullet, "-" | "*" | "+") {
        return true;
    }
    let (number, end) = bullet.split_at(bullet.len().saturating_sub(1));
    !number.is_empty() && matches!(end, "." | ")") && number.chars().all(|c| c.is_ascii_digit())
}

/// Whether a line opens an ORDERED list entry (`1.` / `2)` style) — the
/// list-KIND classifier behind the
/// different-list-separation of [`list_item_add`]. Unordered markers
/// (`-`/`*`/`+`) return false; a non-list line returns false too (an
/// adjacent ordered insert then starts a fresh, blank-separated list).
fn is_ordered_list_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    matches!(trimmed[digits..].chars().next(), Some('.' | ')'))
}

/// Whether a line is a list item: a marker followed by whitespace or the
/// end of the line (leading indentation allowed).
fn is_list_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some('-' | '*' | '+') => matches!(chars.next(), None | Some(' ' | '\t')),
        Some(digit) if digit.is_ascii_digit() => {
            let number_len = trimmed.chars().take_while(char::is_ascii_digit).count();
            let rest = &trimmed[number_len..];
            matches!(rest.chars().next(), Some('.' | ')'))
                && matches!(rest.chars().nth(1), None | Some(' ' | '\t'))
        }
        _ => false,
    }
}

/// Byte offset just past the last list item line within `body[start..end]`.
fn last_list_line_end(body: &str, start: usize, end: usize) -> Option<usize> {
    let mut last = None;
    let mut cursor = start;
    for chunk in body[start..end].split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\n', '\r']);
        if is_list_line(line) {
            last = Some(cursor + chunk.len());
        }
        cursor += chunk.len();
    }
    last
}

/// Append `{bullet} {item}` to the last list in the section, or start a new
/// list when the section has none.
///
/// `bullet` must be a list marker (`-`, `*`, `+`, or numbered like `1.`);
/// the item is appended directly after the last run of list lines. A new
/// list is separated from preceding content by a blank line.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `item` is empty or multi-line, or
///   `bullet` is not a list marker.
pub fn list_item_add(
    body: &str,
    section_path: &[&str],
    item: &str,
    bullet: &str,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "list_item_add";
    reject_span_target(body, section_path, op, span)?;
    let section = require_section(body, section_path)?;
    let item = item.trim();
    if item.is_empty() {
        return Err(ParseError::EditFailed {
            op,
            message: "item must not be empty".to_string(),
        });
    }
    if item.contains('\n') {
        return Err(ParseError::EditFailed {
            op,
            message: "item must be a single line".to_string(),
        });
    }
    let bullet = bullet.trim();
    if !is_list_marker(bullet) {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "{bullet:?} is not a list marker; use -, *, + or a numbered marker like 1."
            ),
        });
    }
    let line = format!("{bullet} {item}\n");
    // The section range includes the canonical `## History` / `## Comments`
    // tail children: clamp it so the last-list scan and the
    // insert never target the tail — the new item lands in the section's
    // own content, before the tail.
    let section_end = tail_clamped_end_checked(body, &section, section_path, op, span)?;
    let output = match last_list_line_end(body, section.start, section_end) {
        Some(at) => {
            // The item appends to the list run it lands on — UNLESS the
            // caller's marker kind (ordered vs unordered) differs from
            // the run's own kind: adjacent markers of different kinds
            // are TWO lists (MD032 wants blank-line separation between
            // lists), and the doc comment already promises "a new list
            // is separated from preceding content by a blank line"
            // (the canonical write rule the lint gate
            // enforces for every seam). `at` sits just past the run's
            // final newline, so the adjacent-line probe takes the LAST
            // line of the prefix.
            let adjacent = body[..at].lines().last().unwrap_or("");
            let same_kind = is_ordered_list_line(adjacent) == is_ordered_list_line(bullet);
            // Kind match appends to the run (no blank); a kind change
            // starts a fresh list, blank-line excluded.
            insert_block(body, at, &line, !same_kind)
        }
        None => insert_block(body, section_end, &line, true),
    };
    validate_output(op, output)
}

/// The callout kinds accepted by [`callout_add`].
const CALLOUT_KINDS: [&str; 4] = ["NOTE", "TIP", "WARNING", "DANGER"];

/// Append a `> [!KIND]` callout at the end of the section. `kind` is
/// case-insensitive; every text line is prefixed `> `, blank lines become a
/// bare `>`.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `kind` is not one of NOTE, TIP,
///   WARNING, DANGER.
pub fn callout_add(
    body: &str,
    section_path: &[&str],
    kind: &str,
    text: &str,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "callout_add";
    reject_span_target(body, section_path, op, span)?;
    let section = require_section(body, section_path)?;
    let kind = kind.trim().to_uppercase();
    if !CALLOUT_KINDS.contains(&kind.as_str()) {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "unknown callout kind {kind:?}; expected one of NOTE, TIP, WARNING, DANGER"
            ),
        });
    }
    let mut block = format!("> [!{kind}]\n");
    for line in text.lines() {
        if line.is_empty() {
            block.push_str(">\n");
        } else {
            let _ = writeln!(block, "> {line}");
        }
    }
    validate_output(
        op,
        insert_block(
            body,
            tail_clamped_end_checked(body, &section, section_path, op, span)?,
            &block,
            true,
        ),
    )
}

/// Append a fenced code block at the end of the section.
///
/// The language is **mandatory** (MD040): an empty language errors
/// loudly, naming the MD040 language requirement and listing nask's
/// curated [`CODEBLOCK_LANGS`] allow-list (`text` for plain text). The
/// fence is widened beyond the longest backtick run in `code` so the
/// block always closes — a backtick run at or past the fence length
/// inside the code can never collide with the fence (MD070-safe on
/// write).
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `language` is empty or contains a
///   newline.
pub fn code_block_add(
    body: &str,
    section_path: &[&str],
    language: &str,
    code: &str,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "code_block_add";
    reject_span_target(body, section_path, op, span)?;
    let section = require_section(body, section_path)?;
    let language = language.trim();
    if language.is_empty() {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "language must not be empty: MD040 requires a fence language \
                 (valid: {}) — use `text` for plain text",
                CODEBLOCK_LANGS.join(", ")
            ),
        });
    }
    if language.contains('\n') {
        return Err(ParseError::EditFailed {
            op,
            message: "language must be a single line".to_string(),
        });
    }
    let longest_run = code
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest_run + 1).max("```".to_string());
    let code = ensure_trailing_newline(code);
    let block = format!("{fence}{language}\n{code}{fence}\n");
    validate_output(
        op,
        insert_block(
            body,
            tail_clamped_end_checked(body, &section, section_path, op, span)?,
            &block,
            true,
        ),
    )
}

/// The vault's link-validation context for the edit ops: live node
/// paths (for both link forms), closed-archived issue ids (resolvable
/// as `[[PREFIX-xxxx]]`), and trashed issue ids (never resolvable — a
/// ref to one errors loudly, naming the trash archive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTargets {
    /// Live markdown node paths, vault-relative (`docs/...`,
    /// `issues/...`).
    pub paths: Vec<String>,
    /// `(frontmatter id, vault-relative path)` pairs for every live node
    /// carrying an id — doc IDs resolve for both link forms and a
    /// doc's own id is a self-link.
    pub doc_ids: Vec<(String, String)>,
    /// Closed-archived issue ids, resolvable as `[[PREFIX-xxxx]]`.
    pub archived: Vec<String>,
    /// Trashed issue ids — never resolvable; refs to them error naming
    /// the trash archive.
    pub trashed: Vec<String>,
    /// The configured issues-tree prefix (`issues` by default; the
    /// absolute path for an external store): markdown links into the
    /// issue tree are the always-broken path form, keyed on the vault's
    /// `paths.issues` — never the literal default.
    pub issues_prefix: String,
    /// The configured trash-archive display path (vault-relative; the
    /// default layout's `issues/.archive/trash.jsonl` when the context
    /// is built without a vault): deleted-target messages name the real
    /// archive under custom `paths.issues` layouts.
    pub trash_archive: String,
}

impl Default for LinkTargets {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            doc_ids: Vec::new(),
            archived: Vec::new(),
            trashed: Vec::new(),
            issues_prefix: "issues".to_string(),
            trash_archive: "issues/.archive/trash.jsonl".to_string(),
        }
    }
}

impl LinkTargets {
    /// Build a context with live paths only (no archive context).
    /// Convenient for callers without archive access and for tests.
    #[must_use]
    pub fn live(paths: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self {
            paths: paths
                .into_iter()
                .map(|path| path.as_ref().to_string())
                .collect(),
            ..Self::default()
        }
    }
}

/// Append `[[target]]` (or `[[target|alias]]`) as its own line at the end
/// of the section.
///
/// The target must resolve in the vault — against `targets.paths` (the
/// vault's markdown files, with the graph's exact-then-stem semantics)
/// or a closed-archived issue id (`targets.archived`, `[[PREFIX-xxxx]]`)
/// — and must not resolve only to the doc being edited
/// (`self_target`). A target whose id sits in `targets.trashed` errors
/// loudly, naming the trash archive.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `target` is empty, contains `|` /
///   `]]`, references a deleted issue, or does not resolve, when
///   `alias` contains `]]`, or the output would not re-parse.
pub fn wikilink_add(
    body: &str,
    section_path: &[&str],
    target: &str,
    alias: Option<&str>,
    self_target: &str,
    targets: &LinkTargets,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "wikilink_add";
    reject_span_target(body, section_path, op, span)?;
    let section = require_section(body, section_path)?;
    let (target, alias) = validate_wikilink_args(op, target, alias)?;
    validate_wikilink_target(op, target, self_target, targets)?;
    let line = match alias {
        Some(alias) => format!("[[{target}|{alias}]]\n"),
        None => format!("[[{target}]]\n"),
    };
    validate_output(
        op,
        insert_block(
            body,
            tail_clamped_end_checked(body, &section, section_path, op, span)?,
            &line,
            true,
        ),
    )
}

// ---------------------------------------------------------------------------
// Link ops
// ---------------------------------------------------------------------------

/// A markdown link in a section, with its 1-based index for editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkInfo {
    /// 1-based index (the argument of [`link_edit`] / [`link_remove`]).
    pub index: usize,
    /// The link label, as written.
    pub label: String,
    /// The link destination, as written.
    pub uri: String,
}

/// A wikilink in a section, with its 1-based index for editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikilinkInfo {
    /// 1-based index (the argument of [`wikilink_edit`] /
    /// [`wikilink_remove`]).
    pub index: usize,
    /// The link target, as written.
    pub target: String,
    /// The alias, when present.
    pub alias: Option<String>,
}

/// Validate the label half of a markdown link: non-empty, single-line,
/// no brackets (a label containing them could not re-parse as one link).
fn validate_markdown_label(op: &'static str, label: &str) -> Result<(), ParseError> {
    let fail = |message: String| ParseError::EditFailed { op, message };
    let label = label.trim();
    if label.is_empty() {
        return Err(fail("label must not be empty".to_string()));
    }
    if label.contains('\n') {
        return Err(fail("label must be a single line".to_string()));
    }
    if label.contains(['[', ']']) {
        return Err(fail("label must not contain `[` or `]`".to_string()));
    }
    Ok(())
}

/// Validate the uri half of a markdown link: single-line, no brackets,
/// balanced parentheses, and either an external `http(s)://` URL or a
/// path that resolves without being a self-link — the canonical
/// source-relative form (`./foo.md`, `../family/foo.md`, resolved
/// against the edited file's directory) or a vault-root-relative path
/// like `docs/foo.md`. `issues/...` paths are rejected outright — issue
/// refs must use the `[[PREFIX-xxxx]]` wikilink form (issue paths change
/// on status move and compact to the archive).
fn validate_markdown_uri(
    op: &'static str,
    uri: &str,
    self_target: &str,
    targets: &LinkTargets,
) -> Result<(), ParseError> {
    let fail = |message: String| ParseError::EditFailed { op, message };
    let uri = uri.trim();
    if uri.is_empty() {
        return Err(fail("uri must not be empty".to_string()));
    }
    if uri.chars().any(char::is_whitespace) {
        return Err(fail("uri must not contain whitespace".to_string()));
    }
    if uri.contains(['[', ']']) {
        return Err(fail("uri must not contain `[` or `]`".to_string()));
    }
    let mut depth = 0i32;
    for c in uri.chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err(fail("uri has an unbalanced `)`".to_string()));
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(fail("uri has an unbalanced `(`".to_string()));
    }
    if let Some(idx) = uri.find("://") {
        let scheme = &uri[..idx];
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(fail(format!(
                "unsupported URI scheme {scheme:?}; use an http(s):// URL or a path like \
                 ./foo.md or docs/foo.md"
            )));
        }
        return Ok(());
    }
    let issue_prefix = format!("{}/", targets.issues_prefix);
    if uri.starts_with(&issue_prefix) {
        // The convention message, verbatim: issue paths change on
        // status move and compact to the archive, so issue refs must use
        // the `[[PREFIX-xxxx]]` wikilink form. Identical to the RELISSUE
        // lint, with the uri in the same `({uri})` suffix. Keyed on the
        // configured issues root.
        return Err(fail(format!(
            "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
             compact to the archive ({uri})"
        )));
    }
    if uri.starts_with('/') || uri.contains('\\') {
        return Err(fail(format!(
            "uri {uri:?} must not be absolute: use the canonical source-relative form \
             (./foo.md, ../family/foo.md) or a vault-root-relative path like docs/foo.md"
        )));
    }
    let target = uri.split('#').next().unwrap_or(uri);
    // A live frontmatter doc id resolves to its doc for
    // markdown links too; targeting the doc's own id is a self-link. An
    // id destination is not a path and is written unchanged. The id list
    // spans every live node (docs and issues), so an id that names an
    // issue is refused here: issue refs are the `[[PREFIX-xxxx]]`
    // wikilink form, never a markdown-link destination (the same
    // convention the issue-path checks above enforce).
    let id_path = targets
        .doc_ids
        .iter()
        .find(|(id, _)| *id == graph::normalize_target(target))
        .map(|(_, path)| path.as_str());
    if let Some(id_path) = id_path {
        if id_path == targets.issues_prefix || id_path.starts_with(&issue_prefix) {
            return Err(fail(format!(
                "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
                 compact to the archive ({uri})"
            )));
        }
        if id_path == self_target {
            return Err(fail(format!(
                "uri {uri:?} is a self-link: it resolves to the doc being edited"
            )));
        }
        return Ok(());
    }
    // A path destination resolves through the shared link-form seam: the
    // source-relative form against the edited file's directory, the
    // vault-root form against the vault root.
    let Some(candidate) = crate::link_form::vault_path_of(self_target, target) else {
        return Err(fail(format!(
            "uri {uri:?} does not resolve: expected the canonical source-relative form \
             (./foo.md, ../family/foo.md), a vault-root-relative path like docs/foo.md, or \
             an http(s):// URL"
        )));
    };
    // The convention is spelling-independent, so the check keys on the
    // RESOLVED destination as well as the caller's raw input: the
    // source-relative spelling of an issue path (`../issues/open/x.md`)
    // names the same file as the vault-root form and is rejected with
    // the same message. The input-side check above keeps the
    // caller's own spelling in the message.
    if candidate == targets.issues_prefix || candidate.starts_with(&issue_prefix) {
        return Err(fail(format!(
            "issue refs must use [[PREFIX-xxxx]] — issue paths change on status move and \
             compact to the archive ({uri})"
        )));
    }
    if candidate == self_target {
        return Err(fail(format!(
            "uri {uri:?} is a self-link: it resolves to the doc being edited"
        )));
    }
    if !targets.paths.iter().any(|path| path == &candidate) {
        return Err(fail(format!(
            "uri {uri:?} does not resolve: no doc at that path (refs resolve by frontmatter id \
             `PREFIX-xxxxxx`, vault-root-relative path, or source-relative path; expected a \
             path like ./foo.md or docs/foo.md, or an http(s):// URL)"
        )));
    }
    Ok(())
}

/// Validate a full markdown link (label + uri) before writing it.
fn validate_markdown_link(
    op: &'static str,
    label: &str,
    uri: &str,
    self_target: &str,
    targets: &LinkTargets,
) -> Result<(), ParseError> {
    validate_markdown_label(op, label)?;
    validate_markdown_uri(op, uri, self_target, targets)
}

/// Validate the alias half of a wikilink: trimmed, an empty alias
/// normalises to `None`, and an alias containing `]]` is rejected (it
/// would truncate the emitted link). Shared by
/// [`validate_wikilink_args`] and the alias-only edit path, which must
/// not re-validate an unchanged target.
fn validate_wikilink_alias<'a>(
    op: &'static str,
    alias: Option<&'a str>,
) -> Result<Option<&'a str>, ParseError> {
    let fail = |message: &str| ParseError::EditFailed {
        op,
        message: message.to_string(),
    };
    match alias.and_then(|alias| {
        let alias = alias.trim();
        (!alias.is_empty()).then_some(alias)
    }) {
        Some(alias) if !alias.contains("]]") => Ok(Some(alias)),
        Some(_) => Err(fail("alias must not contain `]]`")),
        None => Ok(None),
    }
}

/// Validate the grammar of a wikilink target and its optional alias —
/// THE one grammar site for every wikilink entry point (`wikilink_add`,
/// `related_add_issue`, `wikilink_edit`). Trims both,
/// rejects an empty target, a target containing `|` (it would split the
/// emitted `[[target|alias]]` early) or `]]` (it would truncate the
/// link), and an alias containing `]]`. An empty alias normalizes to
/// `None`. Grammar only — vault resolution is
/// [`validate_wikilink_target`].
fn validate_wikilink_args<'a>(
    op: &'static str,
    target: &'a str,
    alias: Option<&'a str>,
) -> Result<(&'a str, Option<&'a str>), ParseError> {
    let fail = |message: &str| ParseError::EditFailed {
        op,
        message: message.to_string(),
    };
    let target = target.trim();
    if target.is_empty() {
        return Err(fail("target must not be empty"));
    }
    if target.contains('|') {
        return Err(fail("target must not contain `|` (use the alias argument)"));
    }
    if target.contains("]]") {
        return Err(fail("target must not contain `]]`"));
    }
    let alias = validate_wikilink_alias(op, alias)?;
    Ok((target, alias))
}

/// Validate a wikilink target against the vault's link targets (graph
/// resolution semantics): it must resolve against the live node paths, a
/// live frontmatter doc id, or a closed-archived issue id,
/// and must not resolve only to the doc being edited. A trashed issue id
/// errors loudly, naming the trash archive.
fn validate_wikilink_target(
    op: &'static str,
    target: &str,
    self_target: &str,
    targets: &LinkTargets,
) -> Result<(), ParseError> {
    let fail = |message: String| ParseError::EditFailed { op, message };
    let normalized = graph::normalize_target(target);
    if targets.trashed.iter().any(|id| id == &normalized) {
        return Err(fail(format!(
            "target {target:?} references a deleted issue (in {}) — \
             deleted issues are gone; issue refs must use [[PREFIX-xxxx]] for live or \
             closed-archived issues",
            targets.trash_archive
        )));
    }
    // A live frontmatter doc id resolves to its doc; the pair
    // carries the path so the self-link check can exclude the editor.
    let id_match = targets
        .doc_ids
        .iter()
        .find(|(id, _)| id == &normalized)
        .map(|(_, path)| path.as_str());
    let archived_match = targets.archived.iter().any(|id| id == &normalized);
    if !archived_match
        && id_match.is_none()
        && !graph::target_resolves(targets.paths.iter().map(String::as_str), target)
    {
        return Err(fail(format!(
            "target {target:?} does not resolve to any doc or issue in the vault (refs resolve \
             by frontmatter id `PREFIX-xxxxxx`, vault-relative path, or file stem; issue refs \
             use [[PREFIX-xxxx]])"
        )));
    }
    let resolves_elsewhere = graph::target_resolves(
        targets
            .paths
            .iter()
            .map(String::as_str)
            .filter(|path| *path != self_target),
        target,
    ) || id_match.is_some_and(|path| path != self_target);
    // When an archived record exists for this id but the
    // only live path is the self entity (e.g. a materialized closed
    // issue), the target is still a self-link. The archived record
    // alone doesn't make it "elsewhere" — it's the same entity.
    if !resolves_elsewhere && !archived_match {
        return Err(fail(format!(
            "target {target:?} is a self-link: it resolves only to the entity being edited"
        )));
    }
    Ok(())
}

/// The markdown links within the section named by `section_path`, in
/// source order.
fn links_in_section(body: &str, section_path: &[&str]) -> Result<Vec<MarkdownLink>, ParseError> {
    let section = require_section(body, section_path)?;
    Ok(parse::extract_markdown_links(body)
        .into_iter()
        .filter(|link| link.start >= section.start && link.end <= section.end)
        .collect())
}

/// The wikilinks within the section named by `section_path`, in source
/// order.
fn wikilinks_in_section(body: &str, section_path: &[&str]) -> Result<Vec<Wikilink>, ParseError> {
    let section = require_section(body, section_path)?;
    Ok(parse::extract_wikilinks(body)
        .into_iter()
        .filter(|link| link.start >= section.start && link.end <= section.end)
        .collect())
}

/// Remove the link bytes `[start..end]` from `body`; when the line
/// becomes blank it is dropped entirely (trailing newline included).
fn remove_link_at(
    op: &'static str,
    body: &str,
    start: usize,
    end: usize,
) -> Result<String, ParseError> {
    let line_start = body[..start].rfind('\n').map_or(0, |at| at + 1);
    let line_end = body[end..].find('\n').map_or(body.len(), |at| end + at + 1);
    let line = &body[line_start..line_end];
    let mut new_line = String::with_capacity(line.len());
    new_line.push_str(&line[..start - line_start]);
    new_line.push_str(&line[start - line_start + (end - start)..]);
    let out = if new_line.trim().is_empty() {
        // The line is gone; rejoin the neighbors on clean line
        // boundaries (blank lines never stack past one at the splice).
        let mut out = String::with_capacity(body.len());
        out.push_str(&body[..line_start]);
        splice_line(&mut out, &body[line_end..]);
        out
    } else {
        format!("{}{}{}", &body[..line_start], new_line, &body[line_end..])
    };
    validate_output(op, out)
}

/// Whether a line remainder is a bare list marker (a bullet `-`/`*`/`+`
/// or a numbered marker like `1.` with nothing else) — a related-entry
/// line left as only its marker is dropped entirely.
fn is_bare_list_marker(remainder: &str) -> bool {
    let trimmed = remainder.trim();
    if matches!(trimmed, "-" | "*" | "+") {
        return true;
    }
    let Some(digits) = trimmed.strip_suffix('.') else {
        return false;
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Whether a line (leading whitespace ignored) opens with a list marker
/// — a bullet (`-`/`*`/`+`) or a numbered marker (`N.`/`N)`) followed by
/// whitespace or the end of the line.
fn line_starts_with_list_marker(line: &str) -> bool {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix(['-', '*', '+']) {
        return rest.is_empty() || rest.starts_with(char::is_whitespace);
    }
    let digits: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
    let rest = &trimmed[digits.len()..];
    !digits.is_empty()
        && (rest == "." || rest == ")" || rest.starts_with(". ") || rest.starts_with(") "))
}

/// Expand a matched related-link span to its WHOLE list-item line when
/// that line is a list item — single- or multi-link: removing the item
/// removes every link it carries and its trailing annotation together,
/// instead of leaving a mangled `-  — prose` remainder the lint gate
/// rejects and the entry can never be removed. A line
/// without a list marker keeps the span-only removal (the loud lint
/// gate stays the guard for exotic lines).
fn related_entry_span(body: &str, start: usize, end: usize) -> (usize, usize) {
    let line_start = body[..start].rfind('\n').map_or(0, |at| at + 1);
    let line_end = body[end..].find('\n').map_or(body.len(), |at| end + at + 1);
    let line = &body[line_start..line_end];
    if !line_starts_with_list_marker(line) {
        return (start, end);
    }
    // The content end before the line terminator: `remove_related_span`
    // then sees only the terminator as the remainder and drops the line
    // with the shared blank-line binding.
    let content_end = line_start + line.trim_end_matches(['\n', '\r']).len();
    (line_start, content_end)
}

/// Remove one related-entry span; when the line holds nothing but the
/// entry and a list marker, the whole line is dropped (trailing newline
/// included).
fn remove_related_span(
    op: &'static str,
    body: &str,
    start: usize,
    end: usize,
) -> Result<String, ParseError> {
    let line_start = body[..start].rfind('\n').map_or(0, |at| at + 1);
    let line_end = body[end..].find('\n').map_or(body.len(), |at| end + at + 1);
    let line = &body[line_start..line_end];
    let mut remainder = String::with_capacity(line.len());
    remainder.push_str(&line[..start - line_start]);
    remainder.push_str(&line[start - line_start + (end - start)..]);
    let out = if remainder.trim().is_empty() || is_bare_list_marker(&remainder) {
        let mut out = String::with_capacity(body.len());
        out.push_str(&body[..line_start]);
        splice_line(&mut out, &body[line_end..]);
        out
    } else {
        format!("{}{}{}", &body[..line_start], remainder, &body[line_end..])
    };
    validate_output(op, out)
}

/// List the markdown links in the section, each with its 1-based index.
///
/// # Errors
///
/// [`ParseError::SectionNotFound`] when `section_path` matches nothing.
pub fn link_list(body: &str, section_path: &[&str]) -> Result<Vec<LinkInfo>, ParseError> {
    let links = links_in_section(body, section_path)?;
    Ok(links
        .iter()
        .enumerate()
        .map(|(index, link)| LinkInfo {
            index: index + 1,
            label: link.label.clone(),
            uri: link.uri.clone(),
        })
        .collect())
}

/// Append `[label](uri)` as its own line at the end of the section.
///
/// The uri must be an external `http(s)://` URL or a path that resolves
/// to a node in `targets.paths` (the vault's markdown files, as scanned
/// by [`crate::graph::scan_vault`]) — the canonical source-relative form
/// (`./foo.md`, `../family/foo.md`) or a vault-root-relative `docs/...`
/// path — and must not resolve to the doc being edited (`self_target`,
/// its vault-relative path). The write persists the canonical
/// source-relative destination ([`crate::link_form::emit`]).
/// `issues/...` paths are rejected — issue refs must use the
/// `[[PREFIX-xxxx]]` wikilink form.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when the label or uri fails validation
///   or the output would not re-parse.
pub fn link_add(
    body: &str,
    section_path: &[&str],
    label: &str,
    uri: &str,
    self_target: &str,
    targets: &LinkTargets,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "link_add";
    reject_span_target(body, section_path, op, span)?;
    let section = require_section(body, section_path)?;
    validate_markdown_link(op, label, uri, self_target, targets)?;
    let uri = crate::link_form::emit(self_target, uri);
    let line = format!("[{label}]({uri})\n");
    validate_output(
        op,
        insert_block(
            body,
            tail_clamped_end_checked(body, &section, section_path, op, span)?,
            &line,
            true,
        ),
    )
}

/// Replace the label and/or uri of markdown link `index` (1-based) in
/// the section.
///
/// Only the fields actually given are validated; a field left `None`
/// keeps its current value. A given uri is written in the canonical
/// source-relative destination ([`crate::link_form::emit`]). When the
/// replacement equals the current link the call is a byte-stable no-op.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `index` is out of range, neither
///   field is given, a given field fails validation, or the output would
///   not re-parse.
#[expect(
    clippy::too_many_arguments,
    reason = "one link-edit verb: the body, its section address, the entry index, the two optional fields, the link context and the target's span ownership"
)]
pub fn link_edit(
    body: &str,
    section_path: &[&str],
    index: usize,
    label: Option<&str>,
    uri: Option<&str>,
    self_target: &str,
    targets: &LinkTargets,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "link_edit";
    reject_span_target(body, section_path, op, span)?;
    let links = links_in_section(body, section_path)?;
    let Some(link) = index.checked_sub(1).and_then(|i| links.get(i)) else {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "link {index} not found; the section has {} links",
                links.len()
            ),
        });
    };
    if label.is_none() && uri.is_none() {
        return Err(ParseError::EditFailed {
            op,
            message: "nothing to change: give a label and/or a uri".to_string(),
        });
    }
    let new_label = label.map_or(link.label.as_str(), str::trim);
    if label.is_some() {
        validate_markdown_label(op, new_label)?;
    }
    let new_uri = match uri {
        Some(uri) => {
            let uri = uri.trim();
            validate_markdown_uri(op, uri, self_target, targets)?;
            crate::link_form::emit(self_target, uri)
        }
        None => link.uri.clone(),
    };
    let replacement = format!("[{new_label}]({new_uri})");
    if replacement == body[link.start..link.end] {
        return Ok(body.to_string());
    }
    let mut out = String::with_capacity(body.len() + replacement.len());
    out.push_str(&body[..link.start]);
    out.push_str(&replacement);
    out.push_str(&body[link.end..]);
    validate_output(op, out)
}

/// Remove markdown link `index` (1-based) from the section; a line left
/// blank by the removal is dropped entirely.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `index` is out of range or the
///   output would not re-parse.
pub fn link_remove(
    body: &str,
    section_path: &[&str],
    index: usize,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "link_remove";
    reject_span_target(body, section_path, op, span)?;
    let links = links_in_section(body, section_path)?;
    let Some(link) = index.checked_sub(1).and_then(|i| links.get(i)) else {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "link {index} not found; the section has {} links",
                links.len()
            ),
        });
    };
    remove_link_at(op, body, link.start, link.end)
}

/// Append `- [label](uri)` to the `## Related` section, creating it at
/// the end of the document when missing.
///
/// The uri is validated exactly like [`link_add`] (the canonical
/// source-relative form or a vault-root-relative `docs/...` path, or an
/// external `http(s)://` URL; `issues/...` paths are rejected — issue
/// refs must use `[[PREFIX-xxxx]]` wikilinks via [`related_add_issue`]),
/// and the write persists the canonical source-relative destination.
///
/// # Errors
///
/// [`ParseError::EditFailed`] when the label or uri fails validation or
/// the output would not re-parse.
pub fn related_add(
    body: &str,
    label: &str,
    uri: &str,
    self_target: &str,
    targets: &LinkTargets,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "related_add";
    let uri = uri.trim();
    let label = label.trim();
    validate_markdown_link(op, label, uri, self_target, targets)?;
    let uri = crate::link_form::emit(self_target, uri);
    let item = format!("- [{label}]({uri})\n");
    related_insert(body, &item, span)
}

/// The kinds of entry a `## Related` section may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelatedEntryKind {
    /// A standard `[label](uri)` markdown link (docs and external urls).
    Link,
    /// A `[[target]]` / `[[target|alias]]` wikilink (issue refs).
    Wikilink,
}

/// One entry of a `## Related` section, with its 1-based position in
/// source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedEntry {
    /// 1-based position in source order (not a write-op address;
    /// [`related_remove`] matches by target).
    pub index: usize,
    /// Whether the entry is a markdown link or a wikilink.
    pub kind: RelatedEntryKind,
    /// The link label, or the wikilink alias when present.
    pub label: Option<String>,
    /// The link uri, or the wikilink target.
    pub target: String,
}

/// Append `- [[target]]` (or `- [[target|alias]]`) to the `## Related`
/// section, creating it when missing (canonical tail order — before
/// `## History` / `## Comments`).
///
/// The target is validated exactly like [`wikilink_add`]: it must
/// resolve against the live node paths or a closed-archived issue id
/// ([`LinkTargets::archived`]), must not be a self-link, and a trashed
/// id errors loudly naming the trash archive.
///
/// # Errors
///
/// [`ParseError::EditFailed`] when the target is empty, contains `|` /
/// `]]`, references a deleted issue, or does not resolve, when `alias`
/// contains `]]`, or the output would not re-parse.
pub fn related_add_issue(
    body: &str,
    target: &str,
    alias: Option<&str>,
    self_target: &str,
    targets: &LinkTargets,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "related_add_issue";
    let (target, alias) = validate_wikilink_args(op, target, alias)?;
    validate_wikilink_target(op, target, self_target, targets)?;
    let line = match alias {
        Some(alias) => format!("- [[{target}|{alias}]]\n"),
        None => format!("- [[{target}]]\n"),
    };
    related_insert(body, &line, span)
}

/// The `## Related` section, when present: found by title at any depth
/// (the template convention: a level-2 `## Related` as the final
/// section), preferring the last one in document order.
fn related_section(body: &str) -> Option<parse::Heading> {
    parse::flat_headings(body)
        .into_iter()
        .rev()
        .find(|heading| heading.level >= 2 && heading.title == "Related")
}

/// Byte offset just past a section's **leading filler run**: the heading
/// line and the directly following blank and HTML-comment lines (the
/// template's `<!-- ... -->` guidance). The run stops at the first
/// non-blank, non-comment line — so the first Related entry inserts
/// right under the section's own heading content, BEFORE any details
/// block the section may already carry (the heading-anchored
/// section end extends past a foreign details block into the managed
/// tail on a folded body — landing the entry behind it once the
/// fold/unfold machinery materializes it).
fn leading_filler_end(body: &str, section: &parse::Heading) -> usize {
    let mut at = body[section.start..section.end]
        .find('\n')
        .map_or(section.end, |nl| section.start + nl + 1);
    let mut in_comment = false;
    for chunk in body[at..section.end].split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\n', '\r']);
        let trimmed = line.trim_start();
        if in_comment {
            if trimmed.contains("-->") {
                in_comment = false;
            }
            at += chunk.len();
            continue;
        }
        if trimmed.is_empty() {
            at += chunk.len();
            continue;
        }
        if trimmed.starts_with("<!--") {
            if !trimmed.contains("-->") {
                in_comment = true;
            }
            at += chunk.len();
            continue;
        }
        break;
    }
    at
}

/// Byte offset just past the LAST list-item line of the section's own
/// entry run — the consecutive list lines directly following the
/// leading filler ([`leading_filler_end`]). Foreign content (a details
/// block, another heading) terminates the run, so a new entry never
/// appends inside a foreign element that followed the section's list
/// (the heading-anchored section range extends past such
/// content into the managed tail on a folded body). `None` when the
/// section has no entry list yet (the caller then starts the run at the
/// filler end).
fn entry_run_last_line_end(body: &str, section: &parse::Heading) -> Option<usize> {
    let mut cursor = leading_filler_end(body, section);
    let mut last = None;
    for chunk in body[cursor..section.end].split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\n', '\r']);
        if is_list_line(line) {
            cursor += chunk.len();
            last = Some(cursor);
            continue;
        }
        if line.trim().is_empty() {
            cursor += chunk.len();
            continue;
        }
        break;
    }
    last
}

/// Insert one list item into the `## Related` section, creating the
/// section when missing. A fresh section lands at the end of the
/// document — or before `## History` / `## Comments` when either exists
/// (the canonical tail order is `## Related` → `## History` →
/// `## Comments`; a section after `## History` trips the HISTORY lint
/// rule).
fn related_insert(body: &str, item: &str, span: SpanOwnership) -> Result<String, ParseError> {
    let op = "related_insert";
    // A retry with the same target must not duplicate
    // the entry — when the exact line is already in the section the
    // call is a byte-stable no-op (the caller treats an unchanged body
    // as an idempotent success).
    let line = item.strip_suffix('\n').unwrap_or(item);
    if let Some(section) = related_section(body)
        && body[section.start..section.end].lines().any(|l| l == line)
    {
        return Ok(body.to_string());
    }
    let output = if let Some(section) = related_section(body) {
        match entry_run_last_line_end(body, &section) {
            Some(at) => insert_block(body, at, item, false),
            None => insert_block(body, leading_filler_end(body, &section), item, true),
        }
    } else {
        let block = format!("## Related\n\n{item}");
        // The canonical tail order is `## Related` before `## History` /
        // `## Comments`. A context that owns no managed section has no
        // tail: its authored headings are ordinary content, so a fresh
        // `## Related` lands at the end of the document.
        let suffix = (span == SpanOwnership::Managed)
            .then(|| {
                parse::flat_headings(body).into_iter().find(|heading| {
                    heading.level >= 2 && matches!(heading.title.as_str(), "History" | "Comments")
                })
            })
            .flatten();
        match suffix {
            // The extra newline keeps a blank line between the new
            // section and the heading it is inserted before.
            Some(heading) => insert_block(body, heading.start, &format!("{block}\n"), true),
            None => insert_block(body, body.len(), &block, true),
        }
    };
    validate_output(op, output)
}

/// List the `## Related` entries (markdown links and wikilinks merged in
/// source order), each with its 1-based index. Empty when the document
/// has no `## Related` section.
#[must_use]
pub fn related_list(body: &str) -> Vec<RelatedEntry> {
    let Some(section) = related_section(body) else {
        return Vec::new();
    };
    let mut spans: Vec<(usize, RelatedEntryKind, Option<String>, String)> = Vec::new();
    for link in parse::extract_markdown_links(body) {
        if link.start >= section.start && link.end <= section.end {
            spans.push((
                link.start,
                RelatedEntryKind::Link,
                Some(link.label),
                link.uri,
            ));
        }
    }
    for link in parse::extract_wikilinks(body) {
        if link.start >= section.start && link.end <= section.end {
            spans.push((
                link.start,
                RelatedEntryKind::Wikilink,
                link.alias,
                link.target,
            ));
        }
    }
    spans.sort_by_key(|span| span.0);
    spans
        .into_iter()
        .enumerate()
        .map(|(index, (_, kind, label, target))| RelatedEntry {
            index: index + 1,
            kind,
            label,
            target,
        })
        .collect()
}

/// Whether a stored `## Related` link destination matches a removal
/// target: byte equality first, then — for path destinations — the same
/// vault-relative target path, so the vault-root form (`docs/foo.md`)
/// and the emitted source-relative form (`./foo.md`, `../family/foo.md`)
/// of one entry match each other. Non-path destinations (external URLs)
/// match byte-wise only.
fn link_target_matches(self_target: &str, stored: &str, target: &str) -> bool {
    let target = target.trim();
    if stored == target {
        return true;
    }
    match (
        crate::link_form::vault_path_of(self_target, stored),
        crate::link_form::vault_path_of(self_target, target),
    ) {
        (Some(stored_path), Some(target_path)) => stored_path == target_path,
        _ => false,
    }
}

/// Remove every `## Related` entry matching `kind` + `target` (a
/// wikilink target match is normalized like the graph; a markdown link
/// matches by *resolved* destination — the vault-root and the emitted
/// source-relative forms of one target match each other — falling back
/// to byte equality for non-path destinations). Returns the new body and
/// the number of entries removed; no match is a byte-stable no-op. The
/// section itself stays even when it becomes empty.
///
/// # Errors
///
/// [`ParseError::EditFailed`] when the output would not re-parse.
pub fn related_remove(
    body: &str,
    kind: RelatedEntryKind,
    target: &str,
    self_target: &str,
) -> Result<(String, usize), ParseError> {
    let op = "related_remove";
    let Some(section) = related_section(body) else {
        return Ok((body.to_string(), 0));
    };
    let normalized = graph::normalize_target(target);
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for link in parse::extract_markdown_links(body) {
        if kind == RelatedEntryKind::Link
            && link.start >= section.start
            && link.end <= section.end
            && link_target_matches(self_target, &link.uri, target)
        {
            spans.push(related_entry_span(body, link.start, link.end));
        }
    }
    for link in parse::extract_wikilinks(body) {
        if kind == RelatedEntryKind::Wikilink
            && link.start >= section.start
            && link.end <= section.end
            && graph::normalize_target(&link.target) == normalized
        {
            spans.push(related_entry_span(body, link.start, link.end));
        }
    }
    if spans.is_empty() {
        return Ok((body.to_string(), 0));
    }
    // Remove highest offsets first so earlier spans stay valid. Whole-item
    // spans for the SAME line (a duplicate target on one item) collapse to
    // one entry — the item is removed once, and the count reports one
    // removal.
    spans.sort_by_key(|span| std::cmp::Reverse(span.0));
    spans.dedup();
    let count = spans.len();
    let mut out = body.to_string();
    for (start, end) in spans {
        out = remove_related_span(op, &out, start, end)?;
    }
    validate_output(op, out).map(|out| (out, count))
}

/// List the wikilinks in the section, each with its 1-based index.
///
/// # Errors
///
/// [`ParseError::SectionNotFound`] when `section_path` matches nothing.
pub fn wikilink_list(body: &str, section_path: &[&str]) -> Result<Vec<WikilinkInfo>, ParseError> {
    let links = wikilinks_in_section(body, section_path)?;
    Ok(links
        .iter()
        .enumerate()
        .map(|(index, link)| WikilinkInfo {
            index: index + 1,
            target: link.target.clone(),
            alias: link.alias.clone(),
        })
        .collect())
}

/// Replace the target and/or alias of wikilink `index` (1-based) in the
/// section.
///
/// `target` `None` keeps the current target; `alias` `None` keeps the
/// current alias, and an empty alias clears it. A given target must
/// resolve in the vault and not be a self-link. When the replacement
/// equals the current link the call is a byte-stable no-op.
///
/// An alias-only edit replaces just the alias bytes in the source: the
/// unchanged target is never re-validated or rebuilt, so a target that
/// carries a masked `|` or `]]` keeps its bytes.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `index` is out of range, neither
///   field is given, a given field fails validation, or the output would
///   not re-parse.
#[expect(
    clippy::too_many_arguments,
    reason = "one wikilink-edit verb: the body, its section address, the entry index, the two optional fields, the link context and the target's span ownership"
)]
pub fn wikilink_edit(
    body: &str,
    section_path: &[&str],
    index: usize,
    target: Option<&str>,
    alias: Option<&str>,
    self_target: &str,
    targets: &LinkTargets,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "wikilink_edit";
    reject_span_target(body, section_path, op, span)?;
    let links = wikilinks_in_section(body, section_path)?;
    let Some(link) = index.checked_sub(1).and_then(|i| links.get(i)) else {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "wikilink {index} not found; the section has {} links",
                links.len()
            ),
        });
    };
    let (new_target, new_alias) = match (target, alias) {
        (Some(new_target), new_alias) => {
            let (validated_target, validated_alias) =
                validate_wikilink_args(op, new_target, new_alias)?;
            validate_wikilink_target(op, validated_target, self_target, targets)?;
            // An explicitly supplied alias wins (an empty one clears the
            // alias); an absent alias keeps the current one.
            let new_alias = if new_alias.is_some() {
                validated_alias
            } else {
                link.alias.as_deref()
            };
            (validated_target, new_alias)
        }
        (None, Some(new_alias)) => {
            // The target is unchanged, so it is neither re-validated nor
            // rebuilt: it may carry masked `|` / `]]` bytes the extractor
            // reads from the unmasked source span. Only the alias grammar
            // is checked, and only the alias byte span is spliced (the
            // first unmasked `|` after `[[` is the separator, mirroring
            // the extractor's mask).
            let validated_alias = validate_wikilink_alias(op, Some(new_alias))?;
            let close = link.end - 2;
            let out = match (
                parse::wikilink_alias_separator(body, link.start, link.end),
                validated_alias,
            ) {
                (Some(separator), Some(alias)) => {
                    splice_span(op, body, separator + 1, close, alias)?
                }
                (Some(separator), None) => splice_span(op, body, separator, close, "")?,
                (None, Some(alias)) => splice_span(op, body, close, close, &format!("|{alias}"))?,
                (None, None) => return Ok(body.to_string()),
            };
            return Ok(out);
        }
        (None, None) => {
            return Err(ParseError::EditFailed {
                op,
                message: "nothing to change: give a target and/or an alias".to_string(),
            });
        }
    };
    let replacement = match new_alias {
        Some(alias) => format!("[[{new_target}|{alias}]]"),
        None => format!("[[{new_target}]]"),
    };
    if replacement == body[link.start..link.end] {
        return Ok(body.to_string());
    }
    splice_span(op, body, link.start, link.end, &replacement)
}

/// Replace the byte span `start..end` of `body` with `replacement` and
/// assert the result still re-parses.
fn splice_span(
    op: &'static str,
    body: &str,
    start: usize,
    end: usize,
    replacement: &str,
) -> Result<String, ParseError> {
    let mut out = String::with_capacity(body.len() + replacement.len());
    out.push_str(&body[..start]);
    out.push_str(replacement);
    out.push_str(&body[end..]);
    validate_output(op, out)
}

/// Remove wikilink `index` (1-based) from the section; a line left blank
/// by the removal is dropped entirely.
///
/// # Errors
///
/// - [`ParseError::SectionNotFound`] when `section_path` matches nothing.
/// - [`ParseError::EditFailed`] when `index` is out of range or the
///   output would not re-parse.
pub fn wikilink_remove(
    body: &str,
    section_path: &[&str],
    index: usize,
    span: SpanOwnership,
) -> Result<String, ParseError> {
    let op = "wikilink_remove";
    reject_span_target(body, section_path, op, span)?;
    let links = wikilinks_in_section(body, section_path)?;
    let Some(link) = index.checked_sub(1).and_then(|i| links.get(i)) else {
        return Err(ParseError::EditFailed {
            op,
            message: format!(
                "wikilink {index} not found; the section has {} links",
                links.len()
            ),
        });
    };
    remove_link_at(op, body, link.start, link.end)
}
