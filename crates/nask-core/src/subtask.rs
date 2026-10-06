// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! In-issue subtask checklists.
//!
//! Subtasks are GFM checkboxes in a dedicated `## Subtasks` body section
//! of the issue markdown:
//!
//! ```markdown
//! ## Subtasks
//!
//! - [ ] Fix the bug
//! - [x] Ship it
//! ```
//!
//! Items are addressed **positionally** (1-based index within the section,
//! counting checkbox items only) — the file-based analogue of GitHub's own
//! tasklist manipulation (a body edit). No synthetic per-item ids in v1.
//!
//! Checklist-shaped text inside **code** (fenced, indented, or inline
//! spans) is never a subtask: extraction runs over a code-masked view of
//! the body, so an evidence quote — including a quoted
//! `## Subtasks` heading — neither becomes an item nor opens the section,
//! and a quoted checklist can never block a close. The close guard-rail
//! reads the same extraction, so guard and report agree by construction.
//!
//! Design decisions:
//!
//! - **Storage**: body checkboxes, NOT frontmatter — body edits are
//!   byte-preserving in the mutation pipeline, survive per-status
//!   subdirectory moves and `$EDITOR` edits automatically.
//! - **Source preservation**: [`set_subtask`] changes exactly the 3-byte
//!   marker (`[ ]` → `[x]`, `[x]`/`[X]` → `[ ]`); everything else is
//!   byte-identical.
//! - **History**: every tool-driven change appends an entry to the
//!   append-only `## History` section:
//!   `- <ts> subtask <n> done by <actor> — <reason>` (reason and actor
//!   optional). The actor is the resolved author identity — see
//!   [`crate::author`] (git-identity chain, never the OS user); the
//!   `"by <actor>"` clause is omitted when the caller passes no actor.
//!   Undo is `set_subtask(.., false, ..)` and is recorded the
//!   same way (`undone`).
//! - **Missing section**: the first `set_subtask` call on an issue without
//!   a `## Subtasks` section creates one with a single item (empty text);
//!   any index above 1 errors with a zero count. A section that EXISTS but
//!   parses to zero visible items (its content is wholly masked code, or
//!   prose only) receives the first item in place — the append path is
//!   only for a genuinely absent heading, so repeated calls can never
//!   duplicate the heading.
//! - **Mutations**: flow through `Issue::record_change` (bumped
//!   `updated_at`, history entry) and the canonical writer re-renders,
//!   so every write produces a consistent document (integrity is
//!   git-native — no stored `content_hash`).
//!
//! The rollup (`2/3 subtasks`) is **computed at read time** — never
//! stored; see [`unchecked_count`]. The close guard-rail lives in
//! [`Issue::close`] / [`Issue::close_checked`].

use std::fmt::Write as _;

use thiserror::Error;

use crate::issue::{Issue, SubtaskEntry};

/// A parsed subtask checklist item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtaskItem {
    /// 1-based position within the `## Subtasks` section (checkbox items
    /// only — prose lines in the section do not count).
    pub index: usize,
    /// Whether the checkbox is checked (`- [x]` / `- [X]`).
    pub done: bool,
    /// The item text after the checkbox marker, trimmed.
    pub text: String,
}

/// The outcome of a [`set_subtask`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtaskChange {
    /// The item after the change.
    pub item: SubtaskItem,
    /// `false` when the item was already in the requested state (no body
    /// edit, no history entry).
    pub changed: bool,
    /// `true` when the `## Subtasks` section was created by this call.
    pub created: bool,
}

/// Errors from parsing and mutating the `## Subtasks` section.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SubtaskError {
    /// The requested index does not exist; `count` is the number of
    /// checkbox items in the section (0 when the issue has no section).
    #[error("subtask index {index} out of range (issue has {count} subtask(s))")]
    IndexOutOfRange {
        /// The requested 1-based checkbox index.
        index: usize,
        /// The number of checkbox items in the section.
        count: usize,
    },
    /// `--reason` was empty after trimming.
    #[error("subtask reason must not be empty after trimming")]
    EmptyReason,
    /// The reason carries a line break: the History renderer emits one
    /// `- ` list item per action, and a raw break would render an entry
    /// the issue can no longer parse.
    #[error(transparent)]
    LineBreak(#[from] crate::line_safety::LineBreakViolation),
}

/// Validate a subtask reason: empty (after trimming) and line breaks are
/// both refused before anything is mutated. Shared with the archive's
/// direct-JSON subtask mutation, so both seams enforce the same contract.
///
/// # Errors
///
/// [`SubtaskError::EmptyReason`] when the reason is empty or whitespace;
/// [`SubtaskError::LineBreak`] when it carries a line break.
pub(crate) fn validate_reason(reason: Option<&str>) -> Result<(), SubtaskError> {
    if reason.is_some_and(|r| r.trim().is_empty()) {
        return Err(SubtaskError::EmptyReason);
    }
    if let Some(reason) = reason {
        crate::line_safety::validate_single_line("subtask reason", reason)?;
    }
    Ok(())
}

/// Parse the `## Subtasks` section of an issue body. Tolerant: items may
/// use `-`/`*`/`+` bullets, `[ ]`/`[x]`/`[X]` markers, optional leading
/// whitespace, and trailing text. The section ends at the next ATX heading
/// (`#...`). Non-checkbox lines inside the section are ignored, and
/// checklist-shaped text inside code — fenced (backtick or tilde
/// fences), indented, or inline spans — is never a subtask
/// (an evidence quote must not block a close). `None` when
/// the body has no `## Subtasks` section or it contains no checkbox
/// items.
#[must_use]
pub fn subtasks(body: &str) -> Option<Vec<SubtaskItem>> {
    locate_subtasks(body).map(|located| located.into_iter().map(|located| located.item).collect())
}

/// The number of unchecked subtask items.
#[must_use]
pub fn unchecked_count(items: &[SubtaskItem]) -> usize {
    items.iter().filter(|item| !item.done).count()
}

/// The number of unchecked subtask items in a raw issue body (0 when the
/// body has no checklist) — the close guard-rail's read.
#[must_use]
pub fn unchecked_in_body(body: &str) -> usize {
    subtasks(body).map_or(0, |items| unchecked_count(&items))
}

/// Check (`done = true`) or un-check (`done = false`) the subtask at
/// 1-based `index`. Source-preserving: only the checkbox marker bytes
/// change; everything else in the body stays byte-identical. When the
/// body has no `## Subtasks` section, `index == 1` creates one with a
/// single item (empty text); any other index errors with a zero count.
///
/// A state change appends a history entry and bumps `updated_at`:
///
/// - `subtask <n> done by <actor> — <reason>`
/// - `subtask <n> undone by <actor> — <reason>`
///
/// (actor and reason clauses optional). Setting an item that already
/// carries the requested state is a no-op: no body edit, no history
/// entry. The reason is validated (trimmed, non-empty, single line)
/// before anything else — a bad argument is reported even when the state
/// would not change.
///
/// # Errors
///
/// - [`SubtaskError::IndexOutOfRange`] when `index` does not exist
///   (count = 0 when the issue has no checkbox items).
/// - [`SubtaskError::EmptyReason`] when `reason` is empty or whitespace.
/// - [`SubtaskError::LineBreak`] when `reason` carries a line break.
pub fn set_subtask(
    issue: &mut Issue,
    index: usize,
    done: bool,
    reason: Option<&str>,
    now: &str,
    actor: Option<&str>,
) -> Result<SubtaskChange, SubtaskError> {
    validate_reason(reason)?;
    let section = locate_section(&issue.body);
    if section.items.is_empty() {
        // No visible items: index 1 creates the first one. When the real
        // section EXISTS (its content is masked code or prose only), the
        // item lands inside it — appending a second heading would make
        // the item unaddressable and corrupt the document. A genuinely
        // absent heading appends the section.
        if index != 1 {
            return Err(SubtaskError::IndexOutOfRange { index, count: 0 });
        }
        let marker = if done { "[x]" } else { "[ ]" };
        if section.present {
            let insert = first_item_insert(&section, &issue.body, marker);
            issue.body.insert_str(section.insert_at, &insert);
        } else {
            issue.body.push_str("\n\n## Subtasks\n\n- ");
            issue.body.push_str(marker);
        }
        issue.record_change(now, &history_entry(index, done, reason, actor));
        refresh_structured_state(issue);
        return Ok(SubtaskChange {
            item: SubtaskItem {
                index: 1,
                done,
                text: String::new(),
            },
            changed: true,
            created: !section.present,
        });
    }
    let located = section.items;
    if index == 0 || index > located.len() {
        return Err(SubtaskError::IndexOutOfRange {
            index,
            count: located.len(),
        });
    }
    let target = &located[index - 1];
    if target.item.done == done {
        // No-op: report the item as-is, touch nothing.
        return Ok(SubtaskChange {
            item: target.item.clone(),
            changed: false,
            created: false,
        });
    }
    let marker = if done { "[x]" } else { "[ ]" };
    issue
        .body
        .replace_range(target.marker..target.marker + 3, marker);
    issue.record_change(now, &history_entry(index, done, reason, actor));
    refresh_structured_state(issue);
    Ok(SubtaskChange {
        item: SubtaskItem {
            index,
            done,
            text: target.item.text.clone(),
        },
        changed: true,
        created: false,
    })
}

/// Re-derive the issue's structured `subtasks` state from the body
/// after an in-memory body mutation. The structured state is a
/// parse-time view of the body (the archive record's shape); a
/// struct-serializing write (the archive compaction that follows a
/// materialized write) would otherwise append a stale pre-mutation
/// state — the rule is shared with the `issue_update` subtask op.
fn refresh_structured_state(issue: &mut Issue) {
    issue.subtasks = subtasks(&issue.body)
        .unwrap_or_default()
        .into_iter()
        .map(|item| SubtaskEntry {
            text: item.text,
            done: item.done,
        })
        .collect();
}

/// Source-preserving checkbox flip on a raw body (no `Issue`): locate
/// the item at 1-based `index` in the body's `## Subtasks` section and
/// flip only its marker bytes, returning the new body and the item.
/// Handles the section-less case like [`set_subtask`] (index 1 creates
/// the section with a single item); a no-op state returns the body
/// byte-identical. Shared with the archive's direct-JSON subtask
/// mutation, which edits the archived record's body field in place
/// without re-rendering the document.
///
/// # Errors
///
/// [`SubtaskError::IndexOutOfRange`] when `index` does not exist
/// (count = 0 when the body has no checkbox items).
pub fn set_subtask_in_body(
    body: &str,
    index: usize,
    done: bool,
) -> Result<(String, SubtaskItem), SubtaskError> {
    let section = locate_section(body);
    if section.items.is_empty() {
        if index != 1 {
            return Err(SubtaskError::IndexOutOfRange { index, count: 0 });
        }
        let marker = if done { "[x]" } else { "[ ]" };
        let mut new_body = body.to_string();
        if section.present {
            // Insert into the existing section — never a second heading.
            let insert = first_item_insert(&section, body, marker);
            new_body.insert_str(section.insert_at, &insert);
        } else {
            new_body.push_str("\n\n## Subtasks\n\n- ");
            new_body.push_str(marker);
        }
        return Ok((
            new_body,
            SubtaskItem {
                index: 1,
                done,
                text: String::new(),
            },
        ));
    }
    let located = section.items;
    if index == 0 || index > located.len() {
        return Err(SubtaskError::IndexOutOfRange {
            index,
            count: located.len(),
        });
    }
    let target = &located[index - 1];
    if target.item.done == done {
        return Ok((body.to_string(), target.item.clone()));
    }
    let marker = if done { "[x]" } else { "[ ]" };
    let mut new_body = body.to_string();
    new_body.replace_range(target.marker..target.marker + 3, marker);
    Ok((
        new_body,
        SubtaskItem {
            index,
            done,
            text: target.item.text.clone(),
        },
    ))
}

/// A checkbox item plus its exact marker position in the body — the
/// source-preserving edit anchor.
struct LocatedItem {
    item: SubtaskItem,
    /// Byte offset of the `[` of the checkbox marker.
    marker: usize,
}

/// The `## Subtasks` section as found in a body: whether a real heading
/// exists, where a first item would be inserted, and the visible items.
/// Presence of the SECTION and presence of ITEMS are distinct: a section
/// whose content is wholly masked code (or prose) has `present: true`
/// and an empty `items` list — the shape that must not append a
/// duplicate heading.
struct LocatedSection {
    /// `true` when a real (unmasked) `## Subtasks` heading was seen.
    present: bool,
    /// Byte offset just past the heading line.
    heading_end: usize,
    /// Byte offset just past the heading line and its immediately
    /// following blank-line run — the first-item insert point. Only
    /// meaningful when `present`.
    insert_at: usize,
    /// The located checkbox items (empty when none are visible).
    items: Vec<LocatedItem>,
}

/// Locate the `## Subtasks` section and its checkbox items, with marker
/// offsets. Presence is tracked separately from items: a heading with
/// zero visible items is still a present section.
///
/// Code is masked first ([`crate::parse::strip_code`] — fenced, indented,
/// and inline spans become spaces with byte positions and newlines
/// preserved), so a checklist quoted as evidence never parses as items
/// and a quoted `## Subtasks` heading never opens a section
/// Item text and marker offsets come from the original
/// body; the marker is accepted only when both views agree on its
/// position, so masking can neither invent nor swallow an item.
fn locate_section(body: &str) -> LocatedSection {
    let masked = crate::parse::strip_code(body);
    let mut section = LocatedSection {
        present: false,
        heading_end: 0,
        insert_at: body.len(),
        items: Vec::new(),
    };
    // While true, blank lines advance the first-item insert point; the
    // first non-blank line freezes it (the heading's blank run ended).
    let mut in_heading_gap = false;
    let mut in_section = false;
    let mut line_start = 0usize;
    for line in masked.split_inclusive('\n') {
        let content = line.trim();
        if !in_section {
            if content == "## Subtasks" {
                in_section = true;
                section.present = true;
                section.heading_end = line_start + line.len();
                section.insert_at = section.heading_end;
                in_heading_gap = true;
            }
            line_start += line.len();
            continue;
        }
        if content.starts_with('#') {
            // The section ends at the next heading.
            break;
        }
        // Byte-length-preserving masking: the same slice of the original
        // body holds the item's real text and marker. The heading gap is
        // scanned on the ORIGINAL line: a masked line (the fenced quote
        // directly under the heading) is not blank there, so the insert
        // point stops before it — inserting into a fence would corrupt
        // the document.
        let original = &body[line_start..line_start + line.len()];
        if in_heading_gap {
            if original.trim().is_empty() {
                section.insert_at = line_start + line.len();
            } else {
                in_heading_gap = false;
            }
        }
        if let Some(marker) = marker_end(line)
            && marker_end(original) == Some(marker)
        {
            section.items.push(LocatedItem {
                item: SubtaskItem {
                    index: section.items.len() + 1,
                    done: marker_char(original).is_some_and(|c| c == b'x' || c == b'X'),
                    text: original[marker..].trim().to_string(),
                },
                // The marker's `[` is 3 bytes before its end.
                marker: line_start + marker - 3,
            });
        }
        line_start += line.len();
    }
    section
}

/// Whether the body carries a real `## Subtasks` heading, regardless of
/// visible items — the section-presence half of the extraction contract
/// Crate-internal: the archive seam's `created` flag.
#[must_use]
pub(crate) fn has_subtask_section(body: &str) -> bool {
    locate_section(body).present
}

/// Locate every checkbox item in the `## Subtasks` section with its
/// marker offset. `None` when the body has no section with items.
fn locate_subtasks(body: &str) -> Option<Vec<LocatedItem>> {
    let section = locate_section(body);
    (!section.items.is_empty()).then_some(section.items)
}

/// The insertion text for the first item of an EXISTING section: the
/// item line, separated by a blank line from a heading that has none,
/// and from following content by a blank line. Source-preserving — the
/// surrounding bytes are untouched.
fn first_item_insert(section: &LocatedSection, body: &str, marker: &str) -> String {
    let mut insert = String::new();
    if section.insert_at == section.heading_end {
        // No blank run after the heading: add the separator. One newline
        // when the heading line ended the line; two when the body ended
        // without one (the heading is the last line as-is).
        if body[..section.heading_end].ends_with('\n') {
            insert.push('\n');
        } else {
            insert.push_str("\n\n");
        }
    }
    insert.push_str("- ");
    insert.push_str(marker);
    insert.push('\n');
    if section.insert_at < body.len() {
        insert.push('\n');
    }
    insert
}

/// Build the history entry for a subtask change:
/// `subtask <n> done by <actor> — <reason>` (both clauses optional).
/// Shared with the archive's direct-JSON subtask mutation so live and
/// archived issues record identical entries.
pub(crate) fn history_entry(
    index: usize,
    done: bool,
    reason: Option<&str>,
    actor: Option<&str>,
) -> String {
    let verb = if done { "done" } else { "undone" };
    let mut entry = format!("subtask {index} {verb}");
    if let Some(actor) = actor {
        let _ = write!(entry, " by {actor}");
    }
    if let Some(reason) = reason.filter(|r| !r.trim().is_empty()) {
        let _ = write!(entry, " — {}", reason.trim());
    }
    entry
}

/// The marker character (` `, `x`, or `X`) of a checkbox line, when the
/// line is a checkbox item. `None` otherwise.
fn marker_char(line: &str) -> Option<u8> {
    let end = marker_end(line)?;
    line.as_bytes().get(end - 2).copied()
}

/// The byte offset just past the checkbox marker (`]`) of a checkbox item
/// line: `[optional whitespace][-*+][whitespace][xX ]]`. `None` when the
/// line is not a checkbox item.
fn marker_end(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i >= bytes.len() || !matches!(bytes[i], b'-' | b'*' | b'+') {
        return None;
    }
    i += 1;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i + 2 >= bytes.len() || bytes[i] != b'[' {
        return None;
    }
    if !matches!(bytes[i + 1], b' ' | b'x' | b'X') || bytes[i + 2] != b']' {
        return None;
    }
    Some(i + 3)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)] // tests unwrap freely
    // The behavior tests live in `crates/nask-core/tests/subtask_test.rs`;
    // this module only carries the byte-level marker helpers' coverage.
    use super::{marker_char, marker_end};

    #[test]
    fn marker_helpers_agree_on_checkbox_lines() {
        assert_eq!(marker_end("- [ ] a"), Some(5));
        assert_eq!(marker_char("- [ ] a"), Some(b' '));
        assert_eq!(marker_end("- [x] a"), Some(5));
        assert_eq!(marker_char("- [x] a"), Some(b'x'));
        assert_eq!(marker_end("- [X] a"), Some(5));
        assert_eq!(marker_char("- [X] a"), Some(b'X'));
        assert_eq!(marker_end("  * [x] spaced"), Some(7));
        assert_eq!(marker_end("- [y] bad marker"), None);
        assert_eq!(marker_end("plain text"), None);
        assert_eq!(marker_end("## Subtasks"), None);
    }
}
