// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Managed-section folding: `## History` / `## Comments` as protected
//! `<details>` blocks.
//!
//! The canonical writer emits
//! the tool-managed tail sections — `## History` and `## Comments` — as
//! collapsible `<details><summary>…</summary>…</details>` blocks. The
//! summary carries a count plus do-not-edit guidance pointing at the
//! dedicated tool channel, matching the foldable-tail contract
//! (b1/c1 in the editor-architecture redesign research note):
//!
//! ```markdown
//! <details>
//! <summary>History (2 entries) — auto-generated; use nask history tools, do not edit manually</summary>
//!
//! ## History
//!
//! - 2026-08-01T10:00:00Z created
//! </details>
//! ```
//!
//! The section **heading stays inside the block** — the heading scan
//! ([`crate::parse::flat_headings`]) discovers headings inside HTML
//! blocks, so the HISTORY/COMMENTS last-section lint rules, the
//! [`crate::comment`] parser, and the
//! [`crate::target::protected_ranges`] section protection keep working
//! on folded documents.
//!
//! # Invariants
//!
//! - **Fold wraps only the managed tail**: `## History` and `## Comments`
//!   (per the target-kind policy). `## Related` and `## Subtasks` stay
//!   unwrapped.
//! - **Empty standalone sections stay bare**: a managed heading with no
//!   content is not wrapped when it is the final managed section, so the
//!   bare heading remains byte-identical to the pre-Phase-4 render. An
//!   empty History immediately before a non-empty Comments tail is folded
//!   so the canonical managed-tail order remains stable.
//! - **Unfold is the logical body**: the raw section headings and their
//!   content, exactly as they would appear unwrapped.
//!   [`unfold_managed_tail`] of an already-unfolded body is
//!   byte-identical; [`fold_managed_tail`] of an already-folded body is
//!   byte-identical (idempotent).
//! - **Blank lines surround the block** (MD022/MD031/MD058): one blank
//!   line before the `<details>` line and one after the `</details>` line,
//!   matching the canonical `details` block shape.
//! - **The summary is parseable** by the [`crate::details`] scanner; the
//!   canonical summary text is the machine-readable marker for "this
//!   details block wraps a managed section" (the read-tool marker line).
//!
//! # Read surface
//!
//! [`folded_managed_sections`] reports the folded tail blocks with their
//! counts and summaries. [`managed_section_spans`] reports every managed
//! section span — folded block or bare heading — which drives the
//! compact read surface: managed content is replaced by markers (count +
//! tool pointer) without rendering the managed sections themselves.

use std::fmt::Write as _;

use crate::details;
use crate::edit_ops::SpanOwnership;
use crate::target::{ManagedSection, ProtectionContext};

/// The canonical `<summary>` guidance for a managed section, with the
/// count and the tool pointer.
#[must_use]
pub fn summary_for(section: ManagedSection, count: usize) -> String {
    match section {
        ManagedSection::History => format!(
            "History ({count} {}) — auto-generated; use nask history tools, do not edit manually",
            plural(count)
        ),
        ManagedSection::Comments => format!(
            "Comments ({count} {}) — auto-generated; use nask comment tools, do not edit manually",
            plural(count)
        ),
        ManagedSection::Related => format!(
            "Related ({count} {}) — tool-managed; use nask related tools, do not edit manually",
            plural(count)
        ),
        ManagedSection::Subtasks => format!(
            "Subtasks ({count} {}) — tool-managed; use nask subtask tools, do not edit manually",
            plural(count)
        ),
    }
}

const fn plural(count: usize) -> &'static str {
    if count == 1 { "entry" } else { "entries" }
}

/// Whether a details-block summary is the canonical managed-tail marker
/// for `section` (the read-tool marker line doubles as the detection
/// hook). The `(count)` prefix must match the canonical heading name;
/// the trailing ` — auto-generated; use nask ` / ` — tool-managed; use
/// nask ` clause pins the marker.
fn is_section_summary(section: ManagedSection, summary: &str) -> bool {
    let summary = summary.trim();
    let Some((prefix, _)) = summary.split_once('(') else {
        return false;
    };
    let name = match section {
        ManagedSection::History => "History",
        ManagedSection::Comments => "Comments",
        ManagedSection::Related => "Related",
        ManagedSection::Subtasks => "Subtasks",
    };
    if !prefix.trim_end().eq_ignore_ascii_case(name) {
        return false;
    }
    summary.contains(" — auto-generated; use nask ")
        || summary.contains(" — tool-managed; use nask ")
}

/// Whether a details-block summary is ANY canonical managed-tail marker.
#[must_use]
pub fn is_managed_summary(summary: &str) -> bool {
    [
        ManagedSection::History,
        ManagedSection::Comments,
        ManagedSection::Related,
        ManagedSection::Subtasks,
    ]
    .iter()
    .any(|section| is_section_summary(*section, summary))
}

/// The managed section a marker summary wraps, when any.
#[must_use]
pub fn managed_section_from_summary(summary: &str) -> Option<ManagedSection> {
    [
        ManagedSection::History,
        ManagedSection::Comments,
        ManagedSection::Related,
        ManagedSection::Subtasks,
    ]
    .into_iter()
    .find(|section| is_section_summary(*section, summary))
}

/// Whether a managed-tail line is wrapper-shaped — a `<details>` /
/// `<summary>` / `</details>` tag (any indent, case-insensitive) — rather
/// than section content. Shape alone does not make it structural: only the
/// managed folds' own wrapper lines are allowed
/// ([`managed_wrapper_ranges`]); every other wrapper-shaped line is a stray
/// the next render would drop.
#[must_use]
pub(crate) fn is_folded_wrapper(line: &str) -> bool {
    let line = line.trim_start().to_ascii_lowercase();
    line.starts_with("<details") || line.starts_with("</details") || line.starts_with("<summary")
}

/// The byte ranges of the managed folded blocks' own wrapper lines that
/// legitimately fall inside the section `body[section.0..section.1]`.
///
/// A managed fold contributes wrapper lines to a section slice in exactly
/// two positions: the block's opener lines (`<details>` and its summary)
/// when the block wraps `opener_of`, and the block's `</details>` closer
/// when the block wraps the section. Wrapper-shaped lines anywhere else are
/// strays the render has no slot for: refused loudly, never
/// dropped by the next canonical write.
#[must_use]
pub(crate) fn managed_wrapper_ranges(
    body: &str,
    section: (usize, usize),
    opener_of: Option<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for block in details::details_blocks(body).blocks {
        if !is_managed_summary(&block.summary) {
            continue;
        }
        let wraps =
            |candidate: (usize, usize)| block.start <= candidate.0 && candidate.0 < block.end;
        if block.closed && wraps(section) {
            ranges.push((block.content_end, block.end));
        }
        if let Some(opener) = opener_of
            && wraps(opener)
        {
            ranges.push((block.start, block.content_start));
        }
    }
    ranges
}

/// Whether the wrapper-shaped line at `[start, start + len)` is one of the
/// managed folds' own structural wrapper lines.
#[must_use]
pub(crate) fn wrapper_allowed(ranges: &[(usize, usize)], start: usize, len: usize) -> bool {
    ranges
        .iter()
        .any(|(lo, hi)| start < *hi && *lo < start + len)
}

/// One folded managed-section block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedSection {
    /// Which managed section the block wraps.
    pub section: ManagedSection,
    /// The canonical summary line (with the count).
    pub summary: String,
    /// The entry count shown in the summary (history bullets / comment
    /// thread entries), derived from the block's content.
    pub count: usize,
    /// Byte offset of the `<details>` tag in the body.
    pub start: usize,
    /// Byte offset just past the `</details>` line (its newline included).
    pub end: usize,
}

/// The content end of a managed section: the heading-tree section end for
/// `History`; for `Comments` the shared v2 span end — the first
/// managed-titled level-2 heading after the section, or the body end. A
/// legal comment body may carry a level-1/2 heading line, which closes a
/// heading-tree section range but never the section, so the tree range
/// would truncate the wrapper and its counts.
fn section_content_end(
    body: &str,
    section: ManagedSection,
    heading_start: usize,
    tree_end: usize,
) -> usize {
    if section != ManagedSection::Comments {
        return tree_end;
    }
    crate::comment::comments_span(body)
        .filter(|(start, _)| *start == heading_start)
        .map_or(tree_end, |(_, end)| end)
}

/// The document heading tree with the comments span omitted: every heading
/// whose start offset lies inside the span — the element headings and any
/// heading lines in comment bodies — is dropped, and the `## Comments`
/// heading's section end recomputes to the span end (the terminator
/// heading, or the body end). The span heading itself stays the last
/// structural heading of the span. Without a comments span the body's own
/// tree is returned unchanged.
///
/// This is the scoping authority for structure consumers (the section map,
/// the TOC, the lint section rules): the span is a tool-owned thread, not
/// document structure, and its extent is the shared
/// `comment::comments_span`. The guard seams that must SEE the
/// span (`comment.rs`, the codeblock guard, protected ranges) keep the raw
/// tree.
#[must_use]
pub fn span_scoped_headings(body: &str) -> Vec<crate::parse::Heading> {
    let Some((span_start, span_end)) = crate::comment::comments_span(body) else {
        return crate::parse::headings(body);
    };
    let flat = crate::parse::flat_headings(body)
        .into_iter()
        .filter(|heading| heading.start <= span_start || heading.start >= span_end)
        .map(|heading| (heading.level, heading.title, heading.start))
        .collect();
    crate::parse::build_heading_tree(flat, body.len())
}

/// The flat form of [`span_scoped_headings`]: every heading of the body in
/// document order with the comments span omitted and section ends
/// recomputed against the remaining headings, for consumers that walk
/// headings without section ranges (the TOC, the outline renumbering, the
/// lint section rules).
#[must_use]
pub fn span_scoped_flat_headings(body: &str) -> Vec<crate::parse::Heading> {
    fn walk(heading: crate::parse::Heading, out: &mut Vec<crate::parse::Heading>) {
        out.push(heading.clone());
        for child in heading.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    for heading in span_scoped_headings(body) {
        walk(heading, &mut out);
    }
    out
}

/// Emit a managed section's content with the document's line ending. The
/// History list is tool-written (`- <ts> <action>` entries) and must not
/// mix conventions — the auto-history append joins with a bare LF, which
/// this pass normalises on the next fold. Comment bodies stay verbatim.
fn normalise_history_line_endings(
    section: ManagedSection,
    content: String,
    line_ending: &str,
) -> String {
    if section != ManagedSection::History
        || line_ending != "\r\n"
        || !content.replace("\r\n", "").contains('\n')
    {
        return content;
    }
    content.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Find the folded managed-section blocks of a body, in document order.
///
/// A details block whose summary matches the canonical managed-tail
/// marker for `## History` or `## Comments` is reported. The inner
/// heading (discovered through [`crate::parse::flat_headings`]) yields
/// the entry-count content; when the heading is absent the whole block
/// content region counts.
#[must_use]
pub fn folded_managed_sections(body: &str) -> Vec<FoldedSection> {
    let scan = details::details_blocks(body);
    let headings = crate::parse::flat_headings(body);
    let mut out = Vec::new();
    for block in &scan.blocks {
        let Some((section, summary)) = [ManagedSection::History, ManagedSection::Comments]
            .into_iter()
            .find_map(|section| {
                is_section_summary(section, &block.summary)
                    .then_some((section, block.summary.clone()))
            })
        else {
            continue;
        };
        let heading = headings.iter().find(|h| {
            h.level >= 2
                && h.title == section_heading(section)
                && h.start >= block.content_start
                && h.start < block.content_end
        });
        let count_source = match heading {
            Some(h) => {
                let end = section_content_end(body, section, h.start, h.end);
                &body[h.start..end]
            }
            None => &body[block.content_start..block.content_end],
        };
        let count = count_entries(section, count_source);
        out.push(FoldedSection {
            section,
            summary,
            count,
            start: block.start,
            end: block.end,
        });
    }
    out
}

/// The canonical heading title of a managed section.
#[must_use]
pub const fn section_heading(section: ManagedSection) -> &'static str {
    match section {
        ManagedSection::History => "History",
        ManagedSection::Comments => "Comments",
        ManagedSection::Related => "Related",
        ManagedSection::Subtasks => "Subtasks",
    }
}

/// Count the entries of a managed section's raw content.
///
/// History bullets are `- ` lines. The comment thread is the canonical
/// element sequence (or the legacy fenced YAML list) parsed by
/// [`crate::comment::comments`], falling back to a top-level-yaml-entry
/// count when the section is malformed — the count shown is best-effort;
/// the lint owns malformed sections. Related entries are `- ` lines;
/// subtasks are `- [ ]`/`- [x]` lines.
#[must_use]
pub fn count_entries(section: ManagedSection, content: &str) -> usize {
    match section {
        ManagedSection::History | ManagedSection::Related => content
            .lines()
            .filter(|line| line.trim_start().starts_with("- "))
            .count(),
        ManagedSection::Comments => {
            let after_heading = content.find('\n').map_or("", |nl| &content[nl + 1..]);
            let trimmed = after_heading.trim();
            if trimmed.is_empty() {
                return 0;
            }
            // `comments` expects a body carrying the section heading; the
            // raw slice starts after it, so the synthetic heading supplies
            // the one blank line the canonical content begins with.
            let section_body = format!("## Comments\n{after_heading}");
            crate::comment::comments(&section_body).map_or_else(
                |_| {
                    // Best-effort: count top-level `- id:` entries.
                    after_heading
                        .lines()
                        .filter(|line| line.trim_start().starts_with("- id:"))
                        .count()
                },
                |comments| comments.len() + comments.iter().map(|c| c.replies.len()).sum::<usize>(),
            )
        }
        ManagedSection::Subtasks => content
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                line.starts_with("- [ ]") || line.starts_with("- [x]")
            })
            .count(),
    }
}

/// The canonical folded block for a managed section whose unwrapped
/// content is the raw section text (`## History` heading + entries, or
/// the `## Comments` heading + fence). The block reuses the canonical
/// `details` shape: `<details>\n<summary>{summary}</summary>\n\n{content}</details>\n`.
fn render_folded(
    section: ManagedSection,
    content: &str,
    line_ending: &str,
    trailing_line_ending: bool,
) -> String {
    let count = count_entries(section, content);
    let trailing = if trailing_line_ending {
        line_ending
    } else {
        ""
    };
    format!(
        "<details>{line_ending}<summary>{}</summary>{line_ending}{line_ending}{content}{line_ending}{line_ending}</details>{trailing}",
        summary_for(section, count)
    )
}

/// One provenance piece of the unfolded logical text: a byte range copied
/// verbatim from the original input, or an inserted line ending that maps
/// to an original boundary offset.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OffsetPiece {
    /// Bytes copied verbatim from `original`.
    Copied {
        logical: std::ops::Range<usize>,
        original: std::ops::Range<usize>,
    },
    /// Inserted line-ending bytes mapped to an original boundary offset.
    Inserted {
        logical: std::ops::Range<usize>,
        boundary: usize,
    },
}

impl OffsetPiece {
    const fn logical(&self) -> &std::ops::Range<usize> {
        match self {
            Self::Copied { logical, .. } | Self::Inserted { logical, .. } => logical,
        }
    }
}

/// The original-body offset map of an unfolded logical text: copied
/// segments translate by their original start; inserted line endings map
/// to their boundary offset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct UnfoldOffsetMap {
    pieces: Vec<OffsetPiece>,
}

impl UnfoldOffsetMap {
    fn logical_len(&self) -> usize {
        self.pieces.last().map_or(0, |piece| piece.logical().end)
    }

    /// Map a logical byte offset to the corresponding original-body byte
    /// offset; `None` when `offset` is past the logical text.
    pub(crate) fn original_offset(&self, offset: usize) -> Option<usize> {
        let total = self.logical_len();
        if offset > total {
            return None;
        }
        if self.pieces.is_empty() {
            return (offset == 0).then_some(0);
        }
        if offset == total {
            return Some(match self.pieces.last()? {
                OffsetPiece::Copied { original, .. } => original.end,
                OffsetPiece::Inserted { boundary, .. } => *boundary,
            });
        }
        let piece = self
            .pieces
            .iter()
            .find(|piece| piece.logical().contains(&offset))?;
        Some(match piece {
            OffsetPiece::Copied { logical, original } => original.start + (offset - logical.start),
            OffsetPiece::Inserted { boundary, .. } => *boundary,
        })
    }

    /// Map a boundary at the END of a copied range (the preceding piece)
    /// to its original offset.
    fn boundary_after(&self, offset: usize) -> Option<usize> {
        let total = self.logical_len();
        if offset > total {
            return None;
        }
        if offset == 0 {
            return self.original_offset(0);
        }
        let piece = self
            .pieces
            .iter()
            .find(|piece| piece.logical().start < offset && offset <= piece.logical().end)?;
        Some(match piece {
            OffsetPiece::Copied { logical, original } => original.start + (offset - logical.start),
            OffsetPiece::Inserted { boundary, .. } => *boundary,
        })
    }
}

/// One unfolded logical text and its map back to the caller's original
/// bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MappedUnfold {
    /// The logical body, byte-identical to [`unfold_managed_tail`].
    pub(crate) text: String,
    offsets: UnfoldOffsetMap,
}

impl MappedUnfold {
    /// Map a logical byte offset to the original-body byte offset.
    pub(crate) fn original_offset(&self, offset: usize) -> Option<usize> {
        self.offsets.original_offset(offset)
    }
}

#[derive(Debug, Clone, Default)]
struct MappedText {
    text: String,
    map: UnfoldOffsetMap,
}

impl MappedText {
    fn from_original(body: &str) -> Self {
        let pieces = if body.is_empty() {
            Vec::new()
        } else {
            vec![OffsetPiece::Copied {
                logical: 0..body.len(),
                original: 0..body.len(),
            }]
        };
        Self {
            text: body.to_string(),
            map: UnfoldOffsetMap { pieces },
        }
    }
}

#[derive(Debug, Default)]
struct MapBuilder {
    text: String,
    pieces: Vec<OffsetPiece>,
}

impl MapBuilder {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            text: String::with_capacity(capacity),
            pieces: Vec::new(),
        }
    }

    fn copy_from(&mut self, source: &MappedText, range: std::ops::Range<usize>) {
        if range.start >= range.end {
            return;
        }
        for piece in &source.map.pieces {
            let logical = piece.logical();
            let lo = logical.start.max(range.start);
            let hi = logical.end.min(range.end);
            if lo >= hi {
                continue;
            }
            let new_start = self.text.len();
            self.text.push_str(&source.text[lo..hi]);
            let new_logical = new_start..new_start + (hi - lo);
            match piece {
                OffsetPiece::Copied {
                    logical: source_logical,
                    original,
                } => {
                    let shift = lo - source_logical.start;
                    let length = hi - lo;
                    self.pieces.push(OffsetPiece::Copied {
                        logical: new_logical,
                        original: (original.start + shift)..(original.start + shift + length),
                    });
                }
                OffsetPiece::Inserted { boundary, .. } => {
                    self.pieces.push(OffsetPiece::Inserted {
                        logical: new_logical,
                        boundary: *boundary,
                    });
                }
            }
        }
    }

    fn insert(&mut self, text: &str, boundary: usize) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        self.pieces.push(OffsetPiece::Inserted {
            logical: start..self.text.len(),
            boundary,
        });
    }

    fn finish(self) -> MappedText {
        MappedText {
            text: self.text,
            map: UnfoldOffsetMap {
                pieces: self.pieces,
            },
        }
    }
}

/// Unwrap one folded managed-section block in place, carrying the original
/// offset map through the copied segments.
fn unfold_block_mapped(body: &MappedText, block: &details::DetailsBlock) -> MappedText {
    let text = &body.text;
    let line_ending = line_ending(text);
    let raw = &text[block.content_start..block.content_end];
    // The block's leading blank separator line (a property of the
    // `<details>` shape, not of the logical content).
    let without_prefix = raw.strip_prefix(line_ending).unwrap_or(raw);
    let prefix_len = raw.len() - without_prefix.len();
    let inner = without_prefix.trim_end_matches(['\r', '\n']);
    let inner_start = block.content_start + prefix_len;
    let inner_end = inner_start + inner.len();
    let after_end = &text[block.end..];
    let suffix = after_end.strip_prefix(line_ending).unwrap_or(after_end);
    let suffix_drop = after_end.len() - suffix.len();
    let suffix_start = block.end + suffix_drop;
    let has_suffix = !suffix.is_empty();
    let has_trailing_line_ending = text[..block.end].ends_with('\n');

    let mut out = MapBuilder::with_capacity(text.len());
    out.copy_from(body, 0..block.start);
    if !inner.is_empty() {
        out.copy_from(body, inner_start..inner_end);
        if has_suffix || has_trailing_line_ending {
            let boundary = body.map.boundary_after(inner_end).unwrap_or(inner_end);
            out.insert(line_ending, boundary);
        }
    }
    if has_suffix {
        let boundary = body
            .map
            .original_offset(suffix_start)
            .unwrap_or(suffix_start);
        out.insert(line_ending, boundary);
        out.copy_from(body, suffix_start..text.len());
    }
    out.finish()
}

/// Unwrap every folded managed-section block of a body, returning the
/// logical body (raw `## History` / `## Comments` headings + content)
/// plus the map from logical offsets back to the original bytes.
/// Byte-identical logical output to [`unfold_managed_tail`].
#[must_use]
pub(crate) fn unfold_managed_tail_mapped(body: &str) -> MappedUnfold {
    let mut out = MappedText::from_original(body);
    loop {
        let scan = details::details_blocks(&out.text);
        let Some(block) = scan
            .blocks
            .iter()
            .find(|block| is_managed_summary(&block.summary))
            .cloned()
        else {
            return MappedUnfold {
                text: out.text,
                offsets: out.map,
            };
        };
        out = unfold_block_mapped(&out, &block);
    }
}

/// Unwrap every folded managed-section block of a body, returning the
/// logical body (raw `## History` / `## Comments` headings + content).
/// Byte-identical when the body has no folded managed sections. The
/// inverse law's domain (and the non-canonical-spacing edge) is
/// documented on [`fold_managed_tail`].
#[must_use]
pub fn unfold_managed_tail(body: &str) -> String {
    unfold_managed_tail_mapped(body).text
}

/// Whether a managed section's content carries a `</details>` closer that
/// is matched at DOCUMENT level but not by an opener inside the slice —
/// a close tag whose opener lies outside the section range —
/// a balanced user block crossing the managed heading.
///
/// The slice-local scanner cannot see the outside opener, so such a
/// closer looks like a stray inside the section. It must never be deleted
/// (the user's block would be silently left unclosed), and wrapping the
/// slice would nest the new managed fold inside that block — unstable on
/// the next write. [`fold_managed_tail`] leaves the section bare instead.
fn has_cross_boundary_closer(body: &str, start: usize, end: usize) -> bool {
    let content = &body[start..end];
    let slice_scan = details::details_blocks(content);
    if slice_scan.stray_closes.is_empty() {
        return false;
    }
    let body_ranges = crate::line_edit::byte_ranges(body);
    let doc_stray_starts: Vec<usize> = details::details_blocks(body)
        .stray_closes
        .iter()
        .map(|line| body_ranges[line - 1].0)
        .collect();
    let content_ranges = crate::line_edit::byte_ranges(content);
    slice_scan
        .stray_closes
        .iter()
        .any(|line| !doc_stray_starts.contains(&(start + content_ranges[line - 1].0)))
}

/// Drop the stray `</details>` closer lines the History section's content
/// carries before the content is folded (the normalization),
/// and keep the managed history list tight. The Comments section is never
/// stripped: a literal closer there is legal verbatim body content, and
/// the render-time block scan keeps such a section bare instead.
///
/// Strays are classified at DOCUMENT level: only a line
/// the document-level scan reports as a stray closer AND that falls inside
/// the section range is removed. A closer matched by an opener outside the
/// slice is never touched — deleting it would silently leave that user
/// block unclosed (a slice-local scan alone would classify it as a
/// stray and delete it).
///
/// A stray closer inside the folded content closes the new fold early:
/// the fold's own closer then turns stray (the damage count stays the
/// same while the entries after the stray land outside the block, so the
/// count-only delta gate tolerates the relocated damage). Removing the
/// line — plus one adjacent blank when both neighbours are blank, so the
/// join never gains a double blank — normalizes a pre-damaged tail the
/// same way the other tail hygiene passes do. The removal also uncovers
/// the loose gap the appended entry left after the stray (`- orphan` /
/// blank / `- new`); every blank that separates two kept entry lines is
/// collapsed too, because the canonical history list is tight (MD076)
/// and the write gate would otherwise reject the healed output.
/// Byte-identical when no document-level stray closer falls inside the
/// section.
fn strip_stray_closers(body: &str, start: usize, end: usize) -> String {
    let content = &body[start..end];
    let doc_scan = details::details_blocks(body);
    if doc_scan.stray_closes.is_empty() {
        return content.to_string();
    }
    let body_ranges = crate::line_edit::byte_ranges(body);
    let doc_stray_starts: Vec<usize> = doc_scan
        .stray_closes
        .iter()
        .map(|line| body_ranges[line - 1].0)
        .collect();
    let ranges = crate::line_edit::byte_ranges(content);
    let stray_indices: Vec<usize> = (0..ranges.len())
        .filter(|&index| doc_stray_starts.contains(&(start + ranges[index].0)))
        .collect();
    if stray_indices.is_empty() {
        return content.to_string();
    }
    let line_text = |index: usize| &content[ranges[index].0..ranges[index].1];
    let is_blank = |index: usize| line_text(index).trim().is_empty();
    let is_entry = |index: usize| line_text(index).starts_with("- ");
    let mut removed = vec![false; ranges.len()];
    for &index in &stray_indices {
        removed[index] = true;
    }
    for &index in &stray_indices {
        if index > 0 && index + 1 < removed.len() && is_blank(index - 1) && is_blank(index + 1) {
            removed[index - 1] = true;
        }
    }
    for index in 0..removed.len() {
        if removed[index] || !is_blank(index) {
            continue;
        }
        let previous = (0..index)
            .rev()
            .find(|&line| !removed[line] && !is_blank(line));
        let next = (index + 1..removed.len()).find(|&line| !removed[line] && !is_blank(line));
        if previous.is_some_and(&is_entry) && next.is_some_and(&is_entry) {
            removed[index] = true;
        }
    }
    let mut out = String::with_capacity(content.len());
    for (index, &(line_start, line_end)) in ranges.iter().enumerate() {
        if !removed[index] {
            out.push_str(&content[line_start..line_end]);
        }
    }
    out
}

/// Fold the managed tail sections of a logical body into `<details>`
/// blocks. Idempotent: folding an already-folded body is byte-identical.
/// `## Related` and `## Subtasks` stay unwrapped; an empty section
/// (no content after its heading) stays bare unless another managed tail
/// section follows it.
///
/// The inverse law ([`unfold_managed_tail`] ∘
/// `fold_managed_tail` = identity) holds on the CANONICAL domain: a body
/// with a blank line before every managed heading. On non-canonical
/// input (a hand-edited or imported body whose spacing before a managed
/// heading is not a double line ending — e.g. a whitespace-only line, or
/// no separator at all) the fold canonicalizes the pre-heading separator
/// to the blank-line form the folded `<details>` block requires, and the
/// original spacing bytes are not recoverable at unfold time: one blank
/// line is gained per cycle. No content is lost. Bodies produced by
/// nask's own write pipeline are canonical, so reopen/close round-trips
/// of tool-written issues are byte-stable; the property test enforces the
/// law on this canonical domain (`managed_tail_body`, which filters the
/// non-canonical inputs out — shrink-found).
#[must_use]
pub fn fold_managed_tail(body: &str) -> String {
    let mut out = body.to_string();
    for section in [ManagedSection::History, ManagedSection::Comments] {
        if folded_managed_sections(&out)
            .iter()
            .any(|folded| folded.section == section)
        {
            continue; // already wrapped.
        }
        let Some(heading) = crate::parse::flat_headings(&out)
            .into_iter()
            .find(|h| h.level >= 2 && h.title == section_heading(section))
        else {
            continue;
        };
        // The Comments content end is the shared v2 span end: a legal
        // comment body may carry a level-1/2 heading line, which closes a
        // heading-tree section range but never the section. History keeps
        // the heading-tree range (its entries cannot open a heading).
        let end = section_content_end(&out, section, heading.start, heading.end);
        // Never delete a document-matched closer.
        // A closer inside the slice whose opener lies outside it is a
        // slice-local stray but NOT a document-level stray; deleting it
        // would silently leave the user's balanced block unclosed, and
        // wrapping the slice would nest the managed fold inside that block
        // (unstable on the next write). Leave the section bare instead.
        if has_cross_boundary_closer(&out, heading.start, end) {
            continue;
        }
        // A pre-damaged tail may carry stray
        // `</details>` closers inside the section content (the residue of
        // an earlier churn). Wrapping them verbatim embeds the stray,
        // which closes the new fold early and turns the fold's own closer
        // into the next stray — the count-only delta gate then tolerates
        // the relocated damage. The heal owns the History section only:
        // History entries are tool-written `- <ts> <action>` lines, so a
        // closer there is always residue. In a Comments section the same
        // line is legal verbatim body content, and the render-time block
        // scan below keeps the section bare instead of deleting a byte.
        let content = if section == ManagedSection::History {
            strip_stray_closers(&out, heading.start, end)
        } else {
            out[heading.start..end].to_string()
        };
        let after_heading = content.find('\n').map_or("", |nl| &content[nl + 1..]);
        let has_comments_tail = section == ManagedSection::History
            && crate::parse::flat_headings(&out).iter().any(|candidate| {
                candidate.level >= 2
                    && candidate.title == section_heading(ManagedSection::Comments)
                    && candidate.start > heading.start
            });
        if after_heading.trim().is_empty() && !has_comments_tail {
            continue; // an empty section stays a bare heading.
        }
        let line_ending = line_ending(&out);
        let content = normalise_history_line_endings(section, content, line_ending);
        let content = content.trim_end_matches(['\r', '\n']).to_string();
        let trailing_line_ending = end < out.len() || out.ends_with('\n');
        let block = render_folded(section, &content, line_ending, trailing_line_ending);
        // A wrapper must be a block the fence-aware scanner can close. A
        // legal unpaired fence — or an unbalanced body details block — in
        // the section content fences the wrapper's own closer away, and
        // the emitted block would read as unclosed (`render_folded` emits
        // exactly the wrapper, so the scan sees it in isolation). Leave
        // the section bare then: the section stays fully readable, and the
        // next write folds it again once that body is edited.
        let block_scan = details::details_blocks(&block);
        if block_scan.blocks.len() != 1
            || !block_scan.blocks[0].closed
            || !block_scan.stray_closes.is_empty()
        {
            continue;
        }
        let mut new_out = String::with_capacity(out.len() + block.len());
        let prefix = &out[..heading.start];
        new_out.push_str(prefix);
        let double_line_ending = format!("{line_ending}{line_ending}");
        if !prefix.is_empty() && prefix != line_ending && !prefix.ends_with(&double_line_ending) {
            if prefix.ends_with(line_ending) {
                new_out.push_str(line_ending);
            } else {
                new_out.push_str(&double_line_ending);
            }
        }
        new_out.push_str(&block);
        let suffix = &out[end..];
        if !suffix.is_empty() && !suffix.starts_with(line_ending) {
            new_out.push_str(line_ending);
        }
        new_out.push_str(suffix);
        out = new_out;
    }
    out
}

/// Extend a managed-section protected range to cover its whole enclosing
/// `<details>` block when the heading sits inside one.
///
/// `heading_start`/`heading_end` are the raw heading's section range;
/// returns the widened range (or the input when the heading is not
/// inside a folded block). Used by [`crate::target`] so generic edit
/// operations reject the summary line and closing tag too, not only the
/// inner heading.
#[must_use]
pub fn widen_to_folded_block(
    body: &str,
    heading_start: usize,
    heading_end: usize,
) -> (usize, usize) {
    for folded in folded_managed_sections(body) {
        if folded.start <= heading_start && heading_start < folded.end {
            return (folded.start, folded.end);
        }
    }
    (heading_start, heading_end)
}

/// The byte offset of the `<details>` tag of the managed folded block
/// enclosing `position`, when `position` lies inside one.
///
/// The heading scan discovers the inner `## History` /
/// `## Comments` heading through the fold, so section ranges and tail
/// clamps computed from heading offsets can land *inside* a block. This
/// helper lets callers anchor at the block's real boundary instead.
#[must_use]
pub fn enclosing_folded_block_start(body: &str, position: usize) -> Option<usize> {
    folded_managed_sections(body)
        .iter()
        .find(|folded| folded.start <= position && position < folded.end)
        .map(|folded| folded.start)
}

/// Clamp a section range's end so it never splits a managed folded tail
/// block.
///
/// A section that precedes a folded `## History` / `## Comments` block
/// computes its end at the next same-or-higher-level heading — the
/// block's inner heading, *inside* the `<details>` span. Trusting that
/// offset leaves the block's `<details>`/`<summary>` opener inside the
/// section while its `</details>` closer stays outside: a delete or move
/// built on the range then corrupts the fold, and the write seam's
/// unfold/re-fold cycle re-folds the orphaned closer and appends another
/// on every write. Clamping the end to the block's start
/// keeps the managed block whole. A range that fully contains the block
/// (`end >= folded.end`) is untouched — deleting an ancestor legitimately
/// removes the whole tail.
#[must_use]
pub fn clamp_section_end_to_folded_block(body: &str, start: usize, end: usize) -> usize {
    enclosing_folded_block_start(body, end)
        .filter(|block_start| start <= *block_start && *block_start < end)
        .unwrap_or(end)
}

/// The number of `</details>` closers a mutation INTRODUCES: `after`'s
/// stray closers minus `before`'s (`0` when the count does not grow). The
/// raw delta; [`new_details_damage`] is the gate's span-aware variant —
/// details structure inside a bare `## Comments` span is legal verbatim
/// body content and never counts as introduced damage.
///
/// An output that adds an unmatched closer — a
/// splice or section range that split a folded tail block — is damage the
/// mutation introduced, while closers already present in `before` are
/// tolerated by the same baseline rule the markdown gate applies.
#[must_use]
pub fn new_stray_details_closers(before: &str, after: &str) -> usize {
    details::details_blocks(after)
        .stray_closes
        .len()
        .saturating_sub(details::details_blocks(before).stray_closes.len())
}

/// The number of unclosed `<details>` blocks a mutation INTRODUCES (`0`
/// when the count does not grow) — the opener-side sibling of
/// [`new_stray_details_closers`]: an opener whose
/// closer never arrives is the mirror-image fold damage, and the gate
/// flags it on both seams. The raw delta; [`new_details_damage`] is the
/// gate's span-aware variant.
#[must_use]
pub fn new_unclosed_details_blocks(before: &str, after: &str) -> usize {
    unclosed_details_blocks(after).saturating_sub(unclosed_details_blocks(before))
}

/// The total DETAILS damage a mutation INTRODUCES: new
/// stray closers plus new unclosed blocks. Pre-existing damage stays
/// tolerated by the baseline rule, exactly like the stray-only
/// delta before. Details structure inside a BARE `## Comments` span is
/// legal verbatim body content — the fold layer left the section bare
/// rather than delete a byte — so it never counts as introduced damage;
/// a folded Comments block's span stays fully guarded. The bare-span
/// tolerance is scoped to span ownership (`Managed`): a kind that owns no
/// managed span (plain Markdown) has no verbatim thread, so a user
/// `## Comments` region there counts damage like any other content.
#[must_use]
pub fn new_details_damage(before: &str, after: &str, span: SpanOwnership) -> usize {
    stray_closers_outside_bare_span(after, span)
        .saturating_sub(stray_closers_outside_bare_span(before, span))
        + unclosed_blocks_outside_bare_span(after, span)
            .saturating_sub(unclosed_blocks_outside_bare_span(before, span))
}

/// The managed `## Comments` span of `text` when its section is BARE — no
/// folded Comments block is recognised. Only a bare section may legally
/// carry a literal `</details>` line or an unpaired `<details>` tag in a
/// verbatim body (the render-time wrapper scan refused to fold it, and the
/// fold layer preserves every byte). A folded block's span stays fully
/// guarded. `None` for a kind that owns no managed span
/// ([`SpanOwnership::Unowned`]): the exemption has no subject there.
fn bare_comments_span(text: &str, span: SpanOwnership) -> Option<(usize, usize)> {
    if span == SpanOwnership::Unowned {
        return None;
    }
    if folded_managed_sections(text)
        .iter()
        .any(|folded| folded.section == ManagedSection::Comments)
    {
        return None;
    }
    crate::comment::comments_span(text)
}

/// Stray closers outside a bare Comments span. Details damage inside one is
/// legal verbatim body content, never introduced fold damage.
fn stray_closers_outside_bare_span(text: &str, span: SpanOwnership) -> usize {
    let strays = details::details_blocks(text).stray_closes;
    let Some((span_start, span_end)) = bare_comments_span(text, span) else {
        return strays.len();
    };
    let ranges = crate::line_edit::byte_ranges(text);
    strays
        .iter()
        .filter(|line| {
            let start = ranges[**line - 1].0;
            start < span_start || start >= span_end
        })
        .count()
}

/// Unclosed details blocks outside a bare Comments span — the same rule as
/// [`stray_closers_outside_bare_span`].
fn unclosed_blocks_outside_bare_span(text: &str, span: SpanOwnership) -> usize {
    let blocks = details::details_blocks(text).blocks;
    let Some((span_start, span_end)) = bare_comments_span(text, span) else {
        return blocks.iter().filter(|block| !block.closed).count();
    };
    blocks
        .iter()
        .filter(|block| !(block.closed || (block.start >= span_start && block.start < span_end)))
        .count()
}

/// The unclosed `<details>` blocks of one text: the scanner's blocks whose
/// closer never arrived (`closed: false`).
fn unclosed_details_blocks(text: &str) -> usize {
    details::details_blocks(text)
        .blocks
        .iter()
        .filter(|block| !block.closed)
        .count()
}

/// One managed-section span in a body — folded block or bare heading —
/// with the entry count for the read marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSpan {
    /// The managed section.
    pub section: ManagedSection,
    /// Byte offset of the span start (the `<details>` tag or the bare
    /// heading).
    pub start: usize,
    /// Byte offset just past the span end (the `</details>` line, or
    /// the section end of the bare heading).
    pub end: usize,
    /// Entry count shown in the marker.
    pub count: usize,
}

/// The managed-section spans of a body in document order: folded blocks
/// and bare managed headings with content. Empty for a context that owns
/// no managed section — plain Markdown, whose `## History` is user
/// content, and any register entry, whose body nask did not author.
#[must_use]
pub fn managed_section_spans(body: &str, context: ProtectionContext) -> Vec<ManagedSpan> {
    if !context.owns_managed_sections() {
        return Vec::new();
    }
    let folded = folded_managed_sections(body);
    let mut spans: Vec<ManagedSpan> = folded
        .iter()
        .map(|folded| ManagedSpan {
            section: folded.section,
            start: folded.start,
            end: folded.end,
            count: folded.count,
        })
        .collect();
    for heading in crate::parse::flat_headings(body) {
        if heading.level < 2 {
            continue;
        }
        let Some(section) = crate::target::classify_section(context, &heading.title) else {
            continue;
        };
        if folded
            .iter()
            .any(|folded| folded.start <= heading.start && heading.start < folded.end)
        {
            continue;
        }
        let end = section_content_end(body, section, heading.start, heading.end);
        let section_text = &body[heading.start..end];
        let after_heading = section_text
            .find('\n')
            .map_or("", |nl| &section_text[nl + 1..]);
        if after_heading.trim().is_empty() {
            continue; // an empty section has nothing to hide.
        }
        spans.push(ManagedSpan {
            section,
            start: heading.start,
            end,
            count: count_entries(section, section_text),
        });
    }
    spans.sort_by_key(|span| span.start);
    spans
}

/// Render the compact read body: managed-section spans replaced by
/// HTML-comment markers (count + tool pointer) so managed content never
/// renders in the default read surface, while the document stays
/// lint-clean and the marker stays machine-readable. A context that owns
/// no managed section yields the body unchanged.
#[must_use]
pub fn compact_read_body(body: &str, context: ProtectionContext) -> String {
    let spans = managed_section_spans(body, context);
    if spans.is_empty() {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len());
    let mut cursor = 0;
    for span in spans {
        if span.start > cursor {
            out.push_str(&body[cursor..span.start]);
        }
        let _ = writeln!(
            out,
            "<!-- nask managed: {} -->",
            summary_for(span.section, span.count)
        );
        cursor = span.end;
    }
    out.push_str(&body[cursor..]);
    out
}

/// Return the line ending used by a source body, preferring CRLF when it is
/// present so generated wrapper bytes match the surrounding document.
fn line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::{fold_managed_tail, unfold_managed_tail, unfold_managed_tail_mapped};

    #[test]
    fn unfolded_offset_map_tracks_copied_bytes_and_inserted_line_endings() {
        let logical = "# Doc\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n";
        let folded = fold_managed_tail(logical);
        assert!(folded.contains("<details>"), "{folded}");
        let mapped = unfold_managed_tail_mapped(&folded);
        assert_eq!(mapped.text, unfold_managed_tail(&folded));
        let body = mapped.text.find("Body.").expect("logical body");
        let original_body = folded.find("Body.").expect("folded body");
        assert_eq!(
            mapped.original_offset(body),
            Some(original_body),
            "copied bytes map to their original offset"
        );
        assert_eq!(
            mapped.original_offset(mapped.text.len()),
            Some(original_body + "Body.".len()),
            "the inserted unfolding newline maps to the body end boundary"
        );
        assert_eq!(mapped.original_offset(mapped.text.len() + 1), None);
    }
}
