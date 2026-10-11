// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Heading utilities: GFM anchors, the auto `## Table of Contents`
//! section, and decimal heading renumbering.
//!
//! All functions are pure (`&str` in, `String` / `Vec` out) so both the
//! CLI and the MCP server can call them without I/O.
//!
//! # TOC
//!
//! [`toc_entries`] walks the heading tree ([`crate::parse::headings`],
//! so fenced code blocks never contribute headings), listing levels 2-6
//! in document order with GitHub-style anchors ([`gfm_anchor`]:
//! lowercase, punctuation removed, spaces → hyphens; repeated anchors
//! get `-1`, `-2`, … suffixes like GitHub). The auto `## Table of
//! Contents` heading itself is never listed. [`render_toc`] renders the
//! section block (nested `- [Title](#anchor)` list), and
//! [`insert_toc`] splices it: an existing `## Table of Contents`
//! section is replaced in place, otherwise the section is inserted
//! before the first level-2 heading (`None` when the body has no
//! level-2+ headings — nothing to index, byte-identical pass-through).
//!
//! # Numbering
//!
//! [`renumber_headings`] rewrites heading prefixes in decimal outline
//! form (`1.`, `1.1.`, …). The level-1 title heading is never
//! numbered; levels 2-6 get a number derived from position
//! (`## A` → `## 1. A`; a `###` under it → `### 1.1.`). Skipped levels
//! count as zero (`#### Deep` directly under `## A` → `#### 1.0.1.`),
//! which is deterministic and idempotent. An existing digits-dot
//! prefix is treated as a stale number and replaced; any other title
//! gets the number prepended. Renumbering an already-correct document
//! returns it byte-for-byte.

use std::fmt::Write as _;

use crate::parse;

/// One TOC entry: a heading title with its GitHub anchor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    /// Heading level, `2` to `6` (the level-1 title is never listed).
    pub level: u8,
    /// Plain-text heading title.
    pub title: String,
    /// The `#anchor` target (without the leading `#`).
    pub anchor: String,
}

/// The auto TOC section heading title (level 2, the canonical placement
/// before the first level-2 section).
pub const TOC_HEADING: &str = "Table of Contents";

/// Built-in auto section titles that renumbering never touches (they
/// keep their canonical names so the section-based lint rules and the
/// TOC refresh keep matching by exact title).
const BUILTIN_SECTION_TITLES: &[&str] = &["History", "Comments", "Related", TOC_HEADING];

/// GitHub-style anchor for a heading title: lowercase; every character
/// that is not a letter, digit, space, hyphen, or underscore is removed;
/// spaces become hyphens. Matches how GitHub renders heading links.
#[must_use]
pub fn gfm_anchor(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for ch in title.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() || ch == ' ' || ch == '-' || ch == '_' {
            out.push(if ch == ' ' { '-' } else { ch });
        }
    }
    out
}

/// The TOC entries of a body: levels 2-6 in document order, the auto
/// `## Table of Contents` heading excluded (it must never list itself),
/// anchors deduplicated with `-1`, `-2`, … suffixes (GitHub's scheme).
#[must_use]
pub fn toc_entries(body: &str) -> Vec<TocEntry> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut entries = Vec::new();
    for heading in crate::fold::span_scoped_flat_headings(body) {
        if heading.level < 2 {
            continue;
        }
        if heading.level == 2 && heading.title.eq_ignore_ascii_case(TOC_HEADING) {
            continue;
        }
        let base = gfm_anchor(&heading.title);
        let count = seen.entry(base.clone()).or_insert(0);
        let anchor = if *count == 0 {
            base
        } else {
            format!("{base}-{count}")
        };
        *count += 1;
        entries.push(TocEntry {
            level: heading.level,
            title: heading.title,
            anchor,
        });
    }
    entries
}

/// Render the auto TOC section block for a body: the `## Table of
/// Contents` heading plus a nested link list (level 2 at column 0, each
/// deeper level indented by two spaces). The block ends with exactly one
/// newline; a body with no level-2+ headings renders the bare heading.
#[must_use]
pub fn render_toc(body: &str) -> String {
    let entries = toc_entries(body);
    if entries.is_empty() {
        return format!("## {TOC_HEADING}\n");
    }
    let mut out = format!("## {TOC_HEADING}\n\n");
    for entry in entries {
        out.push_str(&"  ".repeat(usize::from(entry.level) - 2));
        let _ = writeln!(out, "- [{}](#{})", entry.title, entry.anchor);
    }
    out
}

/// The loud, agent-actionable guidance a doc WITHOUT a TOC carries on its
/// `toc` read: why `present` is false and how to get a
/// TOC — insert the computed `block` via `edit` (round-trip stable), or
/// enable the `doc_sections.toc` toggle for the doc type in nask.yaml.
/// Single source of truth for both the MCP `read` tool's `toc` view and
/// the CLI `doc toc` porcelain (never hand-duplicated).
#[must_use]
pub fn toc_missing_note(doc_type: &str) -> String {
    format!(
        "this doc has no `## Table of Contents` (present: false): the auto-TOC \
         toggle (`doc_sections.toc`) is off for doc type `{doc_type}`. Insert the \
         computed `block` above into the body via the `edit` tool (round-trip \
         stable), or enable `toc: true` for the type in nask.yaml to auto-TOC \
         every write."
    )
}

/// Splice the auto TOC section into a body: replace an existing
/// `## Table of Contents` section in place, or insert the section before
/// the first level-2 heading. `None` when the body has no level-2+
/// headings (nothing to index) — the body passes through byte-identical.
/// The inserted/replaced block keeps clean line boundaries.
#[must_use]
pub fn insert_toc(body: &str) -> Option<String> {
    let entries = toc_entries(body);
    if entries.is_empty() {
        return None;
    }
    let block = render_toc(body);
    let headings = parse::flat_headings(body);
    // Replace an existing TOC section (its whole range, so stale entries
    // and trailing blanks go away).
    if let Some(existing) = headings
        .iter()
        .find(|h| h.level == 2 && h.title.eq_ignore_ascii_case(TOC_HEADING))
    {
        let mut out = String::with_capacity(body.len() + block.len());
        out.push_str(&body[..existing.start]);
        out.push_str(&block);
        if existing.end < body.len() {
            out.push('\n');
            out.push_str(&body[existing.end..]);
        }
        return Some(out);
    }
    // Insert before the first level-2 heading.
    let at = headings
        .iter()
        .find(|h| h.level == 2)
        .map_or(body.len(), |h| h.start);
    let prefix = &body[..at];
    let separator = if prefix.is_empty() || prefix.ends_with("\n\n") {
        ""
    } else if prefix.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let mut out = String::with_capacity(body.len() + block.len() + 2);
    out.push_str(prefix);
    out.push_str(separator);
    out.push_str(&block);
    out.push('\n');
    out.push_str(&body[at..]);
    Some(out)
}

/// Renumber headings in decimal outline form (`1.`, `1.1.`, …). The
/// level-1 title heading is never numbered; every level-2+ heading gets
/// its position-derived number. Skipped levels count as zero. An
/// existing digits-dot prefix is replaced (a stale number); any other
/// title gets the number prepended. Idempotent: renumbering an
/// already-correct document returns it byte-for-byte.
///
/// The built-in auto sections are never numbered: a level-2 heading
/// titled `History`, `Comments`, `Related`, or `Table of Contents`
/// (case-insensitive) keeps its canonical name, so the section-based
/// lint rules (HISTORY/COMMENTS/RELATED) and the TOC refresh keep
/// matching by exact title.
#[must_use]
pub fn renumber_headings(body: &str) -> String {
    let headings = crate::fold::span_scoped_flat_headings(body);
    if headings.is_empty() {
        return body.to_string();
    }
    // Forward pass: compute the expected number per heading, recording
    // (start, len, replacement) splices over the raw body.
    let mut counters: Vec<u32> = Vec::new();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for heading in &headings {
        let level = usize::from(heading.level);
        if level < 2 {
            continue;
        }
        // Built-in auto sections keep their canonical names.
        if level == 2
            && BUILTIN_SECTION_TITLES
                .iter()
                .any(|name| heading.title.eq_ignore_ascii_case(name))
        {
            continue;
        }
        // Decimal counters indexed by level - 2; skipped levels reset to
        // zero.
        counters.truncate(level - 1);
        while counters.len() < level - 1 {
            counters.push(0);
        }
        let idx = level - 2;
        counters[idx] += 1;
        let expected = format!(
            "{}. ",
            counters
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(".")
        );
        // The raw heading line: `#`s, optional space, then the raw title
        // (inline markup included).
        let line_end = body[heading.start..]
            .find('\n')
            .map_or(body.len(), |i| heading.start + i);
        let line = &body[heading.start..line_end];
        let hashes = line.len() - line.trim_start_matches('#').len();
        let after = &line[hashes..].trim_start();
        // Parse an existing number prefix: digits-dot runs then spaces.
        let bytes = after.as_bytes();
        let mut i = 0;
        let mut has_prefix = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_prefix = true;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'.' {
                has_prefix = false;
                break;
            }
            i += 1;
        }
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        let rest = if has_prefix { &after[i..] } else { after };
        let new_line = format!("{} {expected}{rest}", "#".repeat(level));
        if new_line != line {
            edits.push((heading.start, line.len(), new_line));
        }
    }
    if edits.is_empty() {
        return body.to_string();
    }
    // Reverse-order splices keep earlier offsets valid.
    let mut out = body.to_string();
    for (start, len, replacement) in edits.into_iter().rev() {
        out.replace_range(start..start + len, &replacement);
    }
    out
}
