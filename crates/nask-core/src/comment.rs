// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc comments: threaded, append-only, stored as markdown.
//!
//! Comments live in a `## Comments` section of a doc body. Each element
//! is an id-bearing heading — `### comment-<id>` for a top-level comment,
//! `#### comment-<id>` for a reply — followed by a visible attribution
//! line (`<author>, <at>`: the full identity and the full RFC3339
//! timestamp) and a verbatim markdown body:
//!
//! ````text
//! ## Comments
//!
//! ### comment-c1
//!
//! Alice <alice@example.com>, 2026-08-06T18:17:53Z
//!
//! First body line.
//!
//! #### comment-c1-r1
//!
//! Bob <bob@example.com>, 2026-08-06T18:18:00Z
//!
//! Reply body.
//! ````
//!
//! The heading text and the attribution line are canonical data, parsed
//! and validated: a hand edit to either is a data edit — whitespace-only
//! differences normalise on the next write, and a malformed record is
//! rejected naming its line and id. The reply tree is derived from the
//! heading level and the `<parent-id>-r<N>` id shape, never stored.
//! Bodies are verbatim: a fence, a heading line, HTML, or the text
//! `## Comments` inside a body is inert content, never structure. The
//! section ends at the next level-2 heading titled `History`, `Comments`,
//! `Related`, or `Subtasks`, or at the end of the body — never at an
//! arbitrary heading line.
//!
//! The parser accepts the canonical form plus four tolerated drifts:
//! whitespace-only attribution differences, an empty section (zero
//! entries), an empty body on read, and a legacy managed `<details>`
//! wrapper around the section. Nothing else is accepted; every rejection
//! names the offending line and id. Every write path rejects an empty
//! body, an element-heading-pattern line, and a level-2 managed-section
//! heading inside a new body.
//!
//! The thread is append-only through the tool: [`comment_add`] appends a
//! top-level comment (ids `c1`, `c2`, ...) or a reply nested under one
//! (ids `<parent>-r1`, `<parent>-r2`, ...), one level deep.
//!
//! # Legacy fenced-YAML read tolerance
//!
//! Until the one-time vault migration has rewritten every
//! comment-carrying file, some of them still carry the retired fenced
//! YAML list; the reader decodes it so the vault keeps parsing, and every
//! write re-emits the canonical section above. The window is read-only —
//! no writer emits the legacy shape — and it dies with the migration,
//! never shipping as product behaviour.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::parse;

/// A single comment. Replies are [`DocComment`]s nested in `replies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DocComment {
    /// Short id unique within the doc (`c1`, `c2`; replies `c1-r1`).
    pub id: String,
    /// The resolved author identity.
    pub author: String,
    /// RFC3339 timestamp of the comment.
    pub at: String,
    /// The comment text (may span lines).
    pub body: String,
    /// Nested replies (one level deep).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<DocComment>,
}

/// Errors from parsing and adding doc comments.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CommentError {
    /// The `## Comments` section is present but its content is not the
    /// canonical element sequence (or the legacy fenced YAML list).
    #[error("malformed comments section: {0}")]
    Malformed(String),
    /// `--reply-to` named a comment that does not exist.
    #[error("reply target not found: {0}")]
    ReplyNotFound(String),
    /// Replies nest one level deep; replying to a reply is rejected.
    #[error("cannot reply to a reply ({0}); replies nest one level deep")]
    NestedReply(String),
    /// `comment_id` named no comment in the thread.
    #[error("comment id `{0}` not found on this target")]
    CommentNotFound(String),
    /// The comment body was empty after trimming.
    #[error("comment body must not be empty after trimming")]
    EmptyBody,
}

/// The result of a [`comment_add`] or [`comment_update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentChange {
    /// The new body text, with the `## Comments` section added or
    /// updated in place.
    pub text: String,
    /// The comment that was added or updated (with its assigned id).
    pub comment: DocComment,
}

/// Parse the comments of a doc body. `Ok(vec![])` when the body has no
/// `## Comments` section or the section is empty. A section whose content
/// is not a canonical element sequence (or the legacy fenced YAML list)
/// is [`CommentError::Malformed`], naming the offending line and id.
///
/// The grammar is defined over the logical body: managed `<details>`
/// wrappers are unwrapped first, so wrapper lines never reach a body.
///
/// # Errors
///
/// [`CommentError::Malformed`] when the `## Comments` section exists but
/// its content does not parse.
pub fn comments(body: &str) -> Result<Vec<DocComment>, CommentError> {
    let logical = crate::fold::unfold_managed_tail(body);
    let Some(section) = comments_section(&logical) else {
        return Ok(Vec::new());
    };
    let content = normalise_newlines(&logical[section.content_start..section.end]);
    let base_line = line_of(&logical, section.content_start);
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut first = 0;
    for (index, line) in content.split('\n').enumerate() {
        if !line.trim().is_empty() {
            first = index;
            break;
        }
    }
    let first_line = content.split('\n').nth(first).unwrap_or("");
    if element_heading(first_line).is_some() {
        return parse_elements(&content, base_line, section.end < logical.len());
    }
    if yaml_fence(&content).is_some() {
        return decode_legacy(&content);
    }
    Err(CommentError::Malformed(format!(
        "line {}: the section content is neither a canonical element sequence nor the \
         fenced comment list",
        base_line + first
    )))
}

/// Append a comment to a doc body, returning the new body and the added
/// comment. With `reply_to`, the comment nests as a reply under the named
/// top-level comment (`<parent>-r<N>` ids); without, it appends as a new
/// top-level comment (`c<N>` ids). The body is trimmed (trailing
/// whitespace only); internal newlines are preserved.
///
/// A missing `## Comments` section is created at the end of the body; an
/// existing section is replaced in place with the canonical section.
///
/// # Errors
///
/// - [`CommentError::EmptyBody`] when `comment_body` is empty or
///   whitespace.
/// - [`CommentError::Malformed`] when the existing section does not parse,
///   when the body carries comment structure (an element-heading line or a
///   level-2 `History` / `Comments` / `Related` / `Subtasks` heading), when
///   `author` is empty or spans lines, when `at` is not RFC3339, or when
///   the existing section carries content the reader does not consume.
/// - [`CommentError::ReplyNotFound`] when `reply_to` matches nothing.
/// - [`CommentError::NestedReply`] when `reply_to` names a nested reply.
pub fn comment_add(
    body: &str,
    comment_body: &str,
    author: &str,
    at: &str,
    reply_to: Option<&str>,
) -> Result<CommentChange, CommentError> {
    let comment_body = validated_body(comment_body)?;
    let author = validated_author(author)?;
    validated_timestamp(at)?;
    let mut existing = comments(body)?;
    let comment = if let Some(parent_id) = reply_to {
        let all_ids: BTreeSet<String> = existing
            .iter()
            .flat_map(all_ids)
            .map(str::to_string)
            .collect();
        if all_ids.contains(parent_id) && !existing.iter().any(|top| top.id == parent_id) {
            return Err(CommentError::NestedReply(parent_id.to_string()));
        }
        let parent = existing
            .iter_mut()
            .find(|top| top.id == parent_id)
            .ok_or_else(|| CommentError::ReplyNotFound(parent_id.to_string()))?;
        let id = next_id(&all_ids, &format!("{parent_id}-r"));
        let comment = DocComment {
            id,
            author: author.to_string(),
            at: at.trim().to_string(),
            body: comment_body.to_string(),
            replies: Vec::new(),
        };
        parent.replies.push(comment.clone());
        comment
    } else {
        let all_ids: BTreeSet<String> = existing
            .iter()
            .flat_map(all_ids)
            .map(str::to_string)
            .collect();
        let id = next_id(&all_ids, "c");
        let comment = DocComment {
            id,
            author: author.to_string(),
            at: at.trim().to_string(),
            body: comment_body.to_string(),
            replies: Vec::new(),
        };
        existing.push(comment.clone());
        comment
    };

    let block = render_block(&existing);
    // The write works on the logical body: the splice replaces the whole
    // section (its managed wrapper included when one exists), and the
    // document fold layer re-wraps the returned section on the
    // full-document write.
    let logical = crate::fold::unfold_managed_tail(body);
    let text = splice_comments(&logical, &block)?;
    Ok(CommentChange { text, comment })
}

/// Replace the body of an existing comment in a doc body, returning the
/// new body and the updated comment. The comment's id, author, and
/// creation time are preserved — only `body` changes (the format carries
/// no edited-at field; an issue records the edit in its history).
///
/// # Errors
///
/// - [`CommentError::EmptyBody`] when `comment_body` is empty or
///   whitespace.
/// - [`CommentError::Malformed`] when the existing section does not parse,
///   when the body carries comment structure (an element-heading line or a
///   level-2 `History` / `Comments` / `Related` / `Subtasks` heading), or
///   when the existing section carries content the reader does not consume.
/// - [`CommentError::CommentNotFound`] when `comment_id` matches no
///   top-level comment or reply.
pub fn comment_update(
    body: &str,
    comment_id: &str,
    comment_body: &str,
) -> Result<CommentChange, CommentError> {
    let comment_body = validated_body(comment_body)?;
    let mut existing = comments(body)?;
    let Some(comment) = update_in_place(&mut existing, comment_id, comment_body) else {
        return Err(CommentError::CommentNotFound(comment_id.to_string()));
    };
    let block = render_block(&existing);
    let logical = crate::fold::unfold_managed_tail(body);
    let text = splice_comments(&logical, &block)?;
    // A byte-identical canonical re-render is a no-op: the input stands
    // unchanged, so no history entry and no `updated` bump follow — on
    // CRLF bytes exactly as on LF.
    if text == logical {
        return Ok(CommentChange {
            text: body.to_string(),
            comment,
        });
    }
    Ok(CommentChange { text, comment })
}

/// The new body of a comment write: trimmed, non-empty, and free of
/// comment structure — an element-heading-pattern line or a level-2
/// managed-section heading would terminate or split the section on the
/// next read, so both are rejected loudly.
fn validated_body(comment_body: &str) -> Result<&str, CommentError> {
    let body = comment_body.trim();
    if body.is_empty() {
        return Err(CommentError::EmptyBody);
    }
    for (index, line) in body.split('\n').enumerate() {
        let line = line.trim_end();
        if element_heading(line).is_some() {
            return Err(CommentError::Malformed(format!(
                "comment body line {}: `{line}` is an element heading, not body content",
                index + 1
            )));
        }
    }
    for heading in parse::flat_headings(body) {
        if heading.level == 2 && managed_title(heading.title.trim()) {
            return Err(CommentError::Malformed(format!(
                "comment body line {}: `## {}` is a managed-section heading, not body content",
                line_of(body, heading.start),
                heading.title.trim()
            )));
        }
    }
    Ok(body)
}

/// The author of a comment write: a non-empty single line. A multiline or
/// empty identity cannot render a parseable attribution line.
fn validated_author(author: &str) -> Result<&str, CommentError> {
    let author = author.trim();
    if author.is_empty() || author.contains(['\n', '\r']) {
        return Err(CommentError::Malformed(format!(
            "the comment author must be one non-empty line: `{author}`"
        )));
    }
    Ok(author)
}

/// The timestamp of a comment write: the attribution line carries a full
/// RFC3339 timestamp, so anything else would emit a section that cannot
/// be parsed back.
fn validated_timestamp(at: &str) -> Result<(), CommentError> {
    if chrono::DateTime::parse_from_rfc3339(at.trim()).is_err() {
        return Err(CommentError::Malformed(format!(
            "the comment timestamp must be RFC3339: `{at}`"
        )));
    }
    Ok(())
}

/// Replace the body of the comment carrying `comment_id`, searching
/// top-level entries and their replies; `None` when no id matches.
fn update_in_place(
    comments: &mut [DocComment],
    comment_id: &str,
    body: &str,
) -> Option<DocComment> {
    for comment in comments.iter_mut() {
        if comment.id == comment_id {
            comment.body = body.to_string();
            return Some(comment.clone());
        }
        if let Some(reply) = update_in_place(&mut comment.replies, comment_id, body) {
            return Some(reply);
        }
    }
    None
}

/// Every id in a comment subtree, including replies.
fn all_ids(comment: &DocComment) -> Vec<&str> {
    let mut ids = vec![comment.id.as_str()];
    for reply in &comment.replies {
        ids.extend(all_ids(reply));
    }
    ids
}

/// The next free id in a namespace: the max numeric suffix of the ids
/// sharing `prefix` plus one (`c1` after `c3`, `c1-r2` after `c1-r1`),
/// skipping any id already taken.
fn next_id(taken: &BTreeSet<String>, prefix: &str) -> String {
    let max = taken
        .iter()
        .filter_map(|id| {
            id.strip_prefix(prefix)
                .and_then(|suffix| suffix.parse::<usize>().ok())
        })
        .max()
        .unwrap_or(0);
    for n in (max + 1).. {
        let candidate = format!("{prefix}{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("comment id space is unbounded")
}

// ---------------------------------------------------------------------------
// Section location
// ---------------------------------------------------------------------------

/// The managed `## Comments` section of a body: the heading line, the
/// content that follows it, and the section end (the terminator heading's
/// start, or the body end).
struct CommentsSection {
    /// Byte offset of the `## Comments` heading line start.
    heading_start: usize,
    /// Byte offset just past the heading line (the content start).
    content_start: usize,
    /// Byte offset of the section end: the first level-2 heading titled
    /// `History`, `Comments`, `Related`, or `Subtasks` after the heading,
    /// or the body end.
    end: usize,
}

/// The managed section heading is the level-2 heading titled `Comments`
/// (trimmed, case-insensitive); deeper headings titled `Comments` are
/// user content.
fn comments_section(body: &str) -> Option<CommentsSection> {
    let headings = parse::flat_headings(body);
    let heading = headings.iter().find(|heading| {
        heading.level == 2 && heading.title.trim().eq_ignore_ascii_case("Comments")
    })?;
    let content_start = body[heading.start..]
        .find('\n')
        .map_or(body.len(), |offset| heading.start + offset + 1);
    let end = headings
        .iter()
        .find(|candidate| {
            candidate.start > heading.start
                && candidate.level == 2
                && managed_title(candidate.title.trim())
        })
        .map_or(body.len(), |candidate| candidate.start);
    Some(CommentsSection {
        heading_start: heading.start,
        content_start,
        end,
    })
}

/// The half-open byte range of the managed `## Comments` section in
/// `body`: the heading line start through the section terminator (its line
/// exclusive), or the body end. `None` when the body carries no managed
/// section. The span covers the whole section — element headings,
/// attribution lines, and verbatim bodies — so consumers that must not
/// write into a thread (the codeblock guard today; lint and link scoping
/// later) share one computation.
pub(crate) fn comments_span(body: &str) -> Option<(usize, usize)> {
    comments_section(body).map(|section| (section.heading_start, section.end))
}

/// The byte range of one parsed comment's verbatim body in the caller's
/// original full-text coordinates. A region's body starts after the
/// attribution line's single blank line and ends at the next element
/// heading line start, the section terminator, or EOF; it excludes its own
/// element heading, attribution line, and every other element's bytes.
/// Supports both top-level (`c1`) and reply (`c1-r1`) ids; unknown ids,
/// missing sections, and non-v2 sections return `None`.
pub(crate) fn comment_body_span(text: &str, comment_id: &str) -> Option<Range<usize>> {
    let logical = crate::fold::unfold_managed_tail_mapped(text);
    let section = comments_section(&logical.text)?;
    let logical_content = &logical.text[section.content_start..section.end];
    let (content, offsets) = normalise_newlines_with_offsets(logical_content);
    let first_nonblank = content.split('\n').find(|line| !line.trim().is_empty())?;
    element_heading(first_nonblank)?;
    let base_line = line_of(&logical.text, section.content_start);
    let terminated = section.end < logical.text.len();
    let regions = scan_regions(&content, base_line, terminated).ok()?;
    let _ = build_tree(regions.clone()).ok()?;
    let region = regions.into_iter().find(|region| region.id == comment_id)?;
    let logical_start = section.content_start + *offsets.get(region.body_span.start)?;
    let logical_end = section.content_start + *offsets.get(region.body_span.end)?;
    let original_start = logical.original_offset(logical_start)?;
    let original_end = logical.original_offset(logical_end)?;
    (original_start <= original_end).then_some(original_start..original_end)
}

/// Whether a heading title names a managed section (the section
/// terminators, matched trimmed and case-insensitively).
fn managed_title(title: &str) -> bool {
    ["History", "Comments", "Related", "Subtasks"]
        .iter()
        .any(|managed| title.eq_ignore_ascii_case(managed))
}

/// Normalise CRLF and lone CR line endings to LF (body bytes are stored
/// LF-only; the parser accepts both document conventions).
fn normalise_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Normalise newlines like [`normalise_newlines`] and return a boundary
/// map from each normalised byte offset back to the original slice offset.
fn normalise_newlines_with_offsets(text: &str) -> (String, Vec<usize>) {
    if !text.contains('\r') {
        return (text.to_string(), (0..=text.len()).collect());
    }
    let mut out = String::with_capacity(text.len());
    let mut offsets = Vec::with_capacity(text.len() + 1);
    offsets.push(0);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                index += if bytes.get(index + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                out.push('\n');
                offsets.push(index);
            }
            b'\n' => {
                index += 1;
                out.push('\n');
                offsets.push(index);
            }
            _ => {
                let Some(character) = text[index..].chars().next() else {
                    break;
                };
                let length = character.len_utf8();
                out.push(character);
                for step in 1..=length {
                    offsets.push(index + step);
                }
                index += length;
            }
        }
    }
    (out, offsets)
}

/// The 1-based line number of `offset` in `text`.
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].bytes().filter(|byte| *byte == b'\n').count() + 1
}

// ---------------------------------------------------------------------------
// Element parsing
// ---------------------------------------------------------------------------

/// An element heading line: `### comment-<id>` (top level) or
/// `#### comment-<id>` (reply), column 0, no trailing text. Returns the
/// level and the id.
fn element_heading(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_end();
    let (level, rest) = line
        .strip_prefix("### ")
        .map(|rest| (3, rest))
        .or_else(|| line.strip_prefix("#### ").map(|rest| (4, rest)))?;
    let id = rest.strip_prefix("comment-")?;
    (!id.is_empty()).then_some((level, id))
}

/// One parsed element region, in document order.
#[derive(Clone)]
struct ElementRegion {
    level: usize,
    id: String,
    author: String,
    at: String,
    body: String,
    line: usize,
    body_span: Range<usize>,
}

/// Parse the canonical element sequence. `base_line` is the 1-based line
/// number of the content's first line, so rejections name the input's
/// lines; `terminated` says a section terminator (rather than the body
/// end) cuts the content, so the last body's separator blank is consumed.
fn parse_elements(
    content: &str,
    base_line: usize,
    terminated: bool,
) -> Result<Vec<DocComment>, CommentError> {
    build_tree(scan_regions(content, base_line, terminated)?)
}

/// Starting byte offset of each line in an LF-only content slice.
fn line_starts(lines: &[&str]) -> Vec<usize> {
    let mut starts = Vec::with_capacity(lines.len());
    let mut cursor = 0usize;
    for line in lines {
        starts.push(cursor);
        cursor += line.len() + 1;
    }
    starts
}

/// Scan the element regions of the canonical sequence, in document order.
fn scan_regions(
    content: &str,
    base_line: usize,
    terminated: bool,
) -> Result<Vec<ElementRegion>, CommentError> {
    // The content is LF-only. The line after a final LF is the terminator
    // artefact, not a line.
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    let starts = line_starts(&lines);
    let line_start = |index: usize| starts.get(index).copied().unwrap_or(content.len());
    let line_no = |index: usize| base_line + index;

    if lines.first().is_none_or(|line| !line.trim().is_empty()) {
        return Err(CommentError::Malformed(format!(
            "line {}: expected exactly one blank line after the `## Comments` heading",
            line_no(0)
        )));
    }
    if lines
        .get(1)
        .and_then(|line| element_heading(line))
        .is_none()
    {
        return Err(CommentError::Malformed(format!(
            "line {}: expected an element heading (`### comment-<id>`) after the blank line",
            line_no(1)
        )));
    }

    let mut regions = Vec::new();
    let mut index = 1;
    while index < lines.len() {
        let Some((level, id)) = element_heading(lines[index]) else {
            break;
        };
        let id = id.to_string();
        let heading_line = line_no(index);
        // Exactly one blank line, then the attribution line.
        if lines
            .get(index + 1)
            .is_none_or(|line| !line.trim().is_empty())
        {
            return Err(CommentError::Malformed(format!(
                "line {}: element heading `comment-{id}` must be followed by exactly one blank line",
                line_no(index + 1)
            )));
        }
        let attribution_index = index + 2;
        let Some(attribution) = lines.get(attribution_index) else {
            return Err(CommentError::Malformed(format!(
                "line {}: element `comment-{id}` has no attribution line (`<author>, <timestamp>`)",
                line_no(attribution_index)
            )));
        };
        let Some((author, at)) = parse_attribution(attribution) else {
            return Err(CommentError::Malformed(format!(
                "line {}: element `comment-{id}` attribution line is not \
                 `<author>, <RFC3339 timestamp>`: `{}`",
                line_no(attribution_index),
                attribution.trim()
            )));
        };
        // Exactly one blank line, then the body. A region that ends at the
        // attribution line — the empty body the write path's
        // trailing-newline normalisation can leave at the section end — is
        // the tolerated empty-body read (`R` empty).
        let body_start = attribution_index + 1;
        if lines
            .get(body_start)
            .is_some_and(|line| !line.trim().is_empty())
        {
            return Err(CommentError::Malformed(format!(
                "line {}: element `comment-{id}` attribution line must be followed by exactly \
                 one blank line",
                line_no(body_start)
            )));
        }
        let body_first = body_start + 1;
        let next = (body_first..lines.len()).find(|&i| element_heading(lines[i]).is_some());
        let body_span = line_start(body_first)..next.map_or(content.len(), line_start);
        let body = if let Some(next) = next {
            let next_id = element_heading(lines[next]).map_or("", |(_, id)| id);
            consume_separator(
                &lines[body_first..next],
                &id,
                line_no(next - 1),
                Some(next_id),
            )?
        } else if terminated {
            consume_separator(&lines[body_first..], &id, line_no(lines.len() - 1), None)?
        } else {
            lines
                .get(body_first..)
                .map_or_else(String::new, |rest| rest.join("\n"))
        };
        regions.push(ElementRegion {
            level,
            id,
            author,
            at,
            body,
            line: heading_line,
            body_span,
        });
        index = next.unwrap_or(lines.len());
    }
    Ok(regions)
}

/// The body of one region. When an element heading or the section
/// terminator follows, the last line must be the separator blank, which
/// is consumed; at the body end the final LF is already the artefact
/// dropped by the scanner.
fn consume_separator(
    region: &[&str],
    id: &str,
    at_line: usize,
    next: Option<&str>,
) -> Result<String, CommentError> {
    match region.last() {
        None => Ok(String::new()),
        Some(last) if last.trim().is_empty() => Ok(region[..region.len() - 1].join("\n")),
        Some(_) => Err(CommentError::Malformed(match next {
            Some(next_id) => format!(
                "line {at_line}: a blank line must separate the body of `comment-{id}` \
                 from the next element `comment-{next_id}`"
            ),
            None => format!(
                "line {at_line}: a blank line must separate the body of `comment-{id}` \
                 from the section terminator"
            ),
        })),
    }
}

/// Build the reply tree from the ordered regions: a level-3 heading is a
/// top-level comment, a level-4 heading a reply that must attach to the
/// nearest preceding top-level comment (`<parent-id>-r<N>`). Duplicate
/// ids and unplaceable replies are rejected.
fn build_tree(regions: Vec<ElementRegion>) -> Result<Vec<DocComment>, CommentError> {
    let mut comments: Vec<DocComment> = Vec::new();
    let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for region in regions {
        if let Some(first) = seen.get(&region.id) {
            return Err(CommentError::Malformed(format!(
                "line {}: duplicate element id `{}` (already defined at line {first})",
                region.line, region.id
            )));
        }
        seen.insert(region.id.clone(), region.line);
        let comment = DocComment {
            id: region.id,
            author: region.author,
            at: region.at,
            body: region.body,
            replies: Vec::new(),
        };
        if region.level == 3 {
            comments.push(comment);
            continue;
        }
        let Some(parent) = comments.last_mut() else {
            return Err(CommentError::Malformed(format!(
                "line {}: reply `comment-{}` appears before any top-level comment",
                region.line, comment.id
            )));
        };
        let expected = format!("{}-r", parent.id);
        let Some(suffix) = comment.id.strip_prefix(&expected) else {
            return Err(CommentError::Malformed(format!(
                "line {}: reply `comment-{}` does not attach to the preceding \
                 top-level comment `{}` (expected an id of the form `{expected}<N>`)",
                region.line, comment.id, parent.id
            )));
        };
        if !reply_number(suffix) {
            return Err(CommentError::Malformed(format!(
                "line {}: reply `comment-{}` must end with `-r<N>`, \
                 `N` a positive decimal integer",
                region.line, comment.id
            )));
        }
        parent.replies.push(comment);
    }
    Ok(comments)
}

/// A reply suffix: a positive decimal integer without leading zeros.
fn reply_number(suffix: &str) -> bool {
    suffix
        .strip_prefix(|ch: char| ch.is_ascii_digit() && ch != '0')
        .is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Parse the attribution line: `<author>, <at>` — the timestamp is
/// anchored at the end of the line, so the final comma is the delimiter
/// and its suffix (trimmed) must be a valid RFC3339 timestamp; the author
/// is the prefix before it, trimmed and non-empty. Trailing content after
/// the timestamp is malformed, never silently discarded.
fn parse_attribution(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    let comma = line.rfind(',')?;
    let at = line[comma + 1..].trim_start();
    if chrono::DateTime::parse_from_rfc3339(at).is_err() {
        return None;
    }
    let author = line[..comma].trim();
    if author.is_empty() {
        return None;
    }
    Some((author.to_string(), at.to_string()))
}

/// Decode the retired fenced YAML comment list.
fn decode_legacy(content: &str) -> Result<Vec<DocComment>, CommentError> {
    let Some((fence_start, fence_end)) = yaml_fence(content) else {
        return Err(CommentError::Malformed(
            "the section is not a canonical comment sequence and carries no decodable \
             legacy `yaml` list"
                .to_string(),
        ));
    };
    serde_yaml::from_str(&content[fence_start..fence_end])
        .map_err(|error| CommentError::Malformed(error.to_string()))
}

/// Whether the section content is the canonical element sequence: the
/// reader's own dispatch ([`comments`]) — its first non-blank line is an
/// element heading. A canonical section is fully modelled by the parser —
/// a `yaml` fence inside a body is content — so the section checks run
/// their retired legacy-block scan for the other shape only.
///
/// Crate-visible so the issue tail seam dispatches exactly as [`comments`]
/// does, never on the bare presence of a `yaml` fence.
pub(crate) fn is_canonical_section(content: &str) -> bool {
    content
        .split('\n')
        .find(|line| !line.trim().is_empty())
        .and_then(element_heading)
        .is_some()
}

/// The byte range of the first fenced block with a `yaml` info string
/// inside `text`.
///
/// Crate-visible so the issue tail seam can tell whether a `## Comments`
/// section carries the reader's block at all — a section without one is
/// refused by the reader itself, never by the tail check.
pub(crate) fn yaml_fence(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let line_end = text[i..].find('\n').map_or(bytes.len(), |n| i + n);
        let line = text[i..line_end].trim_end();
        let marker = if line.starts_with("```") {
            "```"
        } else if line.starts_with("~~~") {
            "~~~"
        } else {
            i = if line_end < bytes.len() {
                line_end + 1
            } else {
                line_end
            };
            continue;
        };
        if line[marker.len()..].trim_start().starts_with("yaml") {
            let content_start = if line_end < bytes.len() {
                line_end + 1
            } else {
                line_end
            };
            // The closer: a line starting with the same marker (at least
            // as long as the opener, per CommonMark).
            let mut j = content_start;
            while j < bytes.len() {
                let line_end2 = text[j..].find('\n').map_or(bytes.len(), |n| j + n);
                if text[j..line_end2].trim_end().starts_with(marker) {
                    return Some((content_start, j));
                }
                j = if line_end2 < bytes.len() {
                    line_end2 + 1
                } else {
                    line_end2
                };
            }
            // Unterminated fence: content runs to the end of the section.
            return Some((content_start, bytes.len()));
        }
        i = if line_end < bytes.len() {
            line_end + 1
        } else {
            line_end
        };
    }
    None
}

// ---------------------------------------------------------------------------
// Canonical rendering
// ---------------------------------------------------------------------------

/// The canonical section content for a comment list: each element's
/// heading, attribution line, and verbatim body, with one blank line
/// between elements. Top-level comments are emitted in ascending
/// allocation order (`c<N>`); replies follow their parent in reply order.
///
/// Crate-visible so issue rendering ([`crate::issue::render_issue`])
/// emits the same canonical block for the `## Comments` section of an
/// issue document.
pub(crate) fn render_block(comments: &[DocComment]) -> String {
    let mut ordered: Vec<&DocComment> = comments.iter().collect();
    ordered.sort_by_key(|comment| {
        comment
            .id
            .strip_prefix('c')
            .and_then(|suffix| suffix.parse::<usize>().ok())
            .unwrap_or(usize::MAX)
    });
    let mut elements: Vec<(usize, &DocComment)> = Vec::new();
    for comment in ordered {
        elements.push((3, comment));
        for reply in &comment.replies {
            elements.push((4, reply));
        }
    }
    let mut out = String::new();
    for (index, (level, comment)) in elements.iter().enumerate() {
        render_element(*level, comment, &mut out);
        if index + 1 < elements.len() && !comment.body.is_empty() {
            out.push('\n');
        }
    }
    out
}

/// Render one element: heading, attribution line, body.
fn render_element(level: usize, comment: &DocComment, out: &mut String) {
    let _ = write!(out, "{} comment-{}\n\n", "#".repeat(level), comment.id);
    let _ = write!(out, "{}, {}\n\n", comment.author.trim(), comment.at.trim());
    out.push_str(&comment.body);
    out.push('\n');
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Splice the canonical `## Comments` section into `body`: replace the
/// existing section in place (refusing unmodelled content), or append a
/// fresh section at the end. A section inside a managed `<details>` block
/// is replaced together with its wrapper. The emitted section adopts the
/// document's line ending, so a CRLF document stays CRLF.
fn splice_comments(body: &str, block: &str) -> Result<String, CommentError> {
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let section = format!(
        "## Comments{eol}{eol}{}",
        block.replace("\r\n", "\n").replace('\n', eol)
    );
    let mut text = String::new();
    if let Some(section_range) = comments_section(body) {
        // The splice replaces the whole section, so content the reader does
        // not consume must be refused first — never dropped in silence.
        check_section(body, (section_range.heading_start, section_range.end))?;
        let (start, end) = crate::fold::widen_to_folded_block(
            body,
            section_range.heading_start,
            section_range.end,
        );
        text.push_str(&body[..start]);
        text.push_str(&section);
        let suffix = &body[end..];
        if !suffix.is_empty() && !suffix.starts_with('\n') {
            text.push_str(eol);
        }
        text.push_str(suffix);
    } else {
        if !body.trim().is_empty() {
            text.push_str(body.trim_end());
            text.push_str(eol);
            text.push_str(eol);
        }
        text.push_str(&section);
    }
    Ok(text)
}

/// The refusal for content in an existing `## Comments` section that the
/// reader does not consume: the add replaces the whole section with the
/// canonical block, so anything else would be dropped in silence.
/// The legacy section admits one fenced YAML block, blank lines,
/// and the managed fold's own structural wrapper lines — never strays.
fn unmodelled_section() -> CommentError {
    CommentError::Malformed(
        "'## Comments' accepts only its comment elements — `### comment-<id>` headings, \
         attribution lines, and bodies; move other content out of the section"
            .to_string(),
    )
}

/// Refuse content in the existing `## Comments` section that the reader
/// does not consume — the splice in [`comment_add`] replaces the whole
/// section, so any other line would vanish on the write. Canonical
/// sections are fully modelled by the parser, so this guards the legacy
/// fenced-YAML shape only.
fn check_section(body: &str, section: (usize, usize)) -> Result<(), CommentError> {
    let slice = &body[section.0..section.1];
    let content = slice.split_once('\n').map_or("", |(_, content)| content);
    // A canonical section is fully modelled: a `yaml` fence inside a body
    // is content, and the parser has already judged the structure.
    if is_canonical_section(content) {
        return Ok(());
    }
    // A section without the reader's fenced block is refused by the reader
    // itself (`Malformed`, naming the missing block) — defer to it.
    if yaml_fence(content).is_none() {
        return Ok(());
    }
    let allowed = crate::fold::managed_wrapper_ranges(body, section, None);
    let mut fence: Option<&str> = None;
    let mut seen_fence = false;
    let mut offset = 0usize;
    for (index, raw) in slice.split('\n').enumerate() {
        let line_start = section.0 + offset;
        offset += raw.len() + 1;
        if index == 0 {
            continue; // the heading line itself
        }
        let line = raw.trim_end();
        if let Some(marker) = fence {
            if line.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if crate::fold::is_folded_wrapper(line) {
            if crate::fold::wrapper_allowed(&allowed, line_start, raw.len()) {
                continue;
            }
            return Err(unmodelled_section());
        }
        match ["```", "~~~"]
            .into_iter()
            .find(|marker| line.starts_with(marker))
        {
            Some(marker)
                if !seen_fence && line[marker.len()..].trim_start().starts_with("yaml") =>
            {
                fence = Some(marker);
                seen_fence = true;
            }
            _ => return Err(unmodelled_section()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::comment_body_span;

    const ALICE_LINE: &str = "Alice <alice@example.com>, 2026-08-06T18:17:53Z";
    const BOB_LINE: &str = "Bob <bob@example.com>, 2026-08-06T18:18:00Z";
    const CAROL_LINE: &str = "Carol <carol@example.com>, 2026-08-06T18:19:00Z";

    #[test]
    fn comment_body_span_maps_each_region_to_its_own_body_bytes() {
        let text = format!(
            "# Doc\n\n## Comments\n\n### comment-c1\n\n{ALICE_LINE}\n\nFirst body.\n\n\
             #### comment-c1-r1\n\n{BOB_LINE}\n\nReply body.\n\n\
             ### comment-c2\n\n{CAROL_LINE}\n\nSecond body.\n"
        );
        let c1 = comment_body_span(&text, "c1").expect("c1 body span");
        assert_eq!(c1.start, text.find("First body.").expect("c1 body start"));
        assert_eq!(
            c1.end,
            text.find("#### comment-c1-r1")
                .expect("reply heading start")
        );
        let c1_text = &text[c1.clone()];
        assert!(c1_text.contains("First body."), "{c1:?}");
        assert!(!c1_text.contains("comment-c1-r1"), "{c1:?}");
        assert!(!c1_text.contains("Alice <"), "{c1:?}");

        let reply = comment_body_span(&text, "c1-r1").expect("reply body span");
        assert_eq!(
            reply.start,
            text.find("Reply body.").expect("reply body start")
        );
        assert_eq!(
            reply.end,
            text.find("### comment-c2").expect("next top-level heading")
        );
        let reply_text = &text[reply.clone()];
        assert!(reply_text.contains("Reply body."), "{reply:?}");
        assert!(!reply_text.contains("First body."), "{reply:?}");
        assert!(!reply_text.contains("Second body."), "{reply:?}");
        assert!(!reply_text.contains("Bob <"), "{reply:?}");

        let c2 = comment_body_span(&text, "c2").expect("c2 body span");
        assert_eq!(c2.start, text.find("Second body.").expect("c2 body start"));
        assert_eq!(c2.end, text.len(), "the last body runs to EOF");
        assert_eq!(comment_body_span(&text, "c9"), None, "unknown id");
    }

    #[test]
    fn comment_body_span_handles_empty_bodies_and_missing_sections() {
        let text = format!(
            "## Comments\n\n### comment-c1\n\n{ALICE_LINE}\n\n\n### comment-c2\n\n\
             {BOB_LINE}\n\nBody\n"
        );
        let span = comment_body_span(&text, "c1").expect("empty body region");
        assert_eq!(span.end, text.find("### comment-c2").expect("next heading"));
        assert!(
            text[span.clone()].trim().is_empty(),
            "the region carries only the separator blank: {span:?}"
        );
        assert!(span.start > text.find("Alice <").expect("attribution"));

        assert_eq!(comment_body_span("## Comments\n", "c1"), None);
        assert_eq!(comment_body_span("# No comments\n\nBody.\n", "c1"), None);
        assert_eq!(
            comment_body_span("## Comments\n\nLegacy text\n", "c1"),
            None
        );
    }

    #[test]
    fn comment_body_span_maps_folded_sections_to_original_coordinates() {
        let logical = format!(
            "---\nid: TEST-fold001\ntitle: Probe\ntype: raw\n---\n\n# Probe\n\n\
             ## Comments\n\n### comment-c1\n\n{ALICE_LINE}\n\n## Probe heading\n\n\
             First body line.\n\n#### comment-c1-r1\n\n{BOB_LINE}\n\nReply body.\n"
        );
        let folded = crate::fold::fold_managed_tail(&logical);
        assert!(folded.contains("<details>"), "{folded}");

        let c1 = comment_body_span(&folded, "c1").expect("c1 folded span");
        assert_eq!(
            c1.start,
            folded.find("## Probe heading").expect("body heading")
        );
        assert_eq!(
            c1.end,
            folded.find("#### comment-c1-r1").expect("reply heading")
        );
        let c1_text = &folded[c1.clone()];
        assert!(c1_text.contains("First body line."), "{c1:?}");
        assert!(!c1_text.contains("## Comments"), "{c1:?}");

        let reply_needle = "Reply body.";
        let reply_offset = folded.find(reply_needle).expect("reply body");
        let reply = comment_body_span(&folded, "c1-r1").expect("reply folded span");
        assert_eq!(reply.start, reply_offset);
        assert_eq!(
            reply.end,
            reply_offset + reply_needle.len(),
            "the inserted unfolding newline maps to the body end boundary"
        );
        assert_eq!(comment_body_span(&folded, "c9"), None);
    }

    #[test]
    fn comment_body_span_maps_crlf_coordinates() {
        let text = format!(
            "# Doc\r\n\r\n## Comments\r\n\r\n### comment-c1\r\n\r\n{ALICE_LINE}\r\n\r\n\
             First body.\r\n\r\n#### comment-c1-r1\r\n\r\n{BOB_LINE}\r\n\r\nReply body.\r\n"
        );
        let c1 = comment_body_span(&text, "c1").expect("c1 crlf span");
        assert_eq!(c1.start, text.find("First body.").expect("c1 body"));
        assert_eq!(
            c1.end,
            text.find("#### comment-c1-r1").expect("reply heading")
        );
        let reply = comment_body_span(&text, "c1-r1").expect("reply crlf span");
        assert_eq!(reply.start, text.find("Reply body.").expect("reply body"));
        assert_eq!(reply.end, text.len());
    }
}
