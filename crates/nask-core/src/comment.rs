// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc comments: threaded, append-only.
//!
//! Comments live in a `## Comments` section of a doc body, as a fenced
//! YAML block:
//!
//! ````text
//! ## Comments
//!
//! ```yaml
//! - id: "c1"
//!   author: "Name"
//!   at: "RFC3339"
//!   body: "..."
//!   replies:
//!     - id: "c1-r1"
//!       author: "Name"
//!       at: "..."
//!       body: "..."
//! ```
//! ````
//!
//! v1 is append-only through the tool: [`comment_add`] appends a
//! top-level comment (ids `c1`, `c2`, ...) or a reply nested under one
//! (ids `<parent>-r1`, `<parent>-r2`, ...), one level deep. All string
//! fields are emitted double-quoted so every value round-trips exactly
//! (no YAML type coercion). A section that is not a parseable comment
//! list is reported loudly ([`CommentError::Malformed`]), never silently
//! overwritten; the lint `COMMENTS` rule flags the same condition.

use std::collections::BTreeSet;
use std::fmt::Write as _;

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
    /// Nested replies (one level deep in v1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<DocComment>,
}

/// Errors from parsing and adding doc comments.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CommentError {
    /// The `## Comments` section is present but its content is not the
    /// canonical fenced YAML block, or the block does not parse into a
    /// comment list.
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
/// is not a parseable fenced YAML comment list is
/// [`CommentError::Malformed`].
///
/// # Errors
///
/// [`CommentError::Malformed`] when the `## Comments` section exists but
/// its content is not a parseable fenced YAML comment list.
pub fn comments(body: &str) -> Result<Vec<DocComment>, CommentError> {
    let Some((start, end)) = comments_section(body) else {
        return Ok(Vec::new());
    };
    // The section range includes the heading line; the content is what
    // follows it.
    let section = &body[start..end];
    let content = match section.find('\n') {
        Some(nl) => &section[nl + 1..],
        None => "",
    };
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let Some((fence_start, fence_end)) = yaml_fence(content) else {
        return Err(CommentError::Malformed(
            "## Comments has no fenced yaml block".to_string(),
        ));
    };
    serde_yaml::from_str(&content[fence_start..fence_end])
        .map_err(|error| CommentError::Malformed(error.to_string()))
}

/// Append a comment to a doc body, returning the new body and the added
/// comment. With `reply_to`, the comment nests as a reply under the named
/// top-level comment (`<parent>-r<N>` ids); without, it appends as a new
/// top-level comment (`c<N>` ids). The body is trimmed (trailing
/// whitespace only); internal newlines are preserved.
///
/// A missing `## Comments` section is created at the end of the body; an
/// existing section is replaced in place with the canonical block.
///
/// # Errors
///
/// - [`CommentError::EmptyBody`] when `comment_body` is empty or
///   whitespace.
/// - [`CommentError::Malformed`] when the existing section does not parse
///   as a comment list.
/// - [`CommentError::ReplyNotFound`] when `reply_to` matches nothing.
/// - [`CommentError::NestedReply`] when `reply_to` names a nested reply.
pub fn comment_add(
    body: &str,
    comment_body: &str,
    author: &str,
    at: &str,
    reply_to: Option<&str>,
) -> Result<CommentChange, CommentError> {
    if comment_body.trim().is_empty() {
        return Err(CommentError::EmptyBody);
    }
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
            at: at.to_string(),
            body: comment_body.trim().to_string(),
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
            at: at.to_string(),
            body: comment_body.trim().to_string(),
            replies: Vec::new(),
        };
        existing.push(comment.clone());
        comment
    };

    let block = render_block(&existing);
    let text = splice_comments(body, &block)?;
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
/// - [`CommentError::Malformed`] when the existing section does not parse
///   as a comment list.
/// - [`CommentError::CommentNotFound`] when `comment_id` matches no
///   top-level comment or reply.
pub fn comment_update(
    body: &str,
    comment_id: &str,
    comment_body: &str,
) -> Result<CommentChange, CommentError> {
    if comment_body.trim().is_empty() {
        return Err(CommentError::EmptyBody);
    }
    let mut existing = comments(body)?;
    let Some(comment) = update_in_place(&mut existing, comment_id, comment_body.trim()) else {
        return Err(CommentError::CommentNotFound(comment_id.to_string()));
    };
    let block = render_block(&existing);
    let text = splice_comments(body, &block)?;
    Ok(CommentChange { text, comment })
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

/// Splice the canonical `## Comments` block into `body`: replace the
/// existing section in place (refusing unmodelled content), or append a
/// fresh section at the end.
fn splice_comments(body: &str, block: &str) -> Result<String, CommentError> {
    let mut text = String::new();
    if let Some((start, end)) = comments_section(body) {
        // The splice replaces the whole section, so content the reader does
        // not consume must be refused first — never dropped in silence.
        check_section(body, (start, end))?;
        text.push_str(&body[..start]);
        let _ = write!(text, "## Comments\n\n{block}");
        if !body[end..].is_empty() {
            // Restore the blank line before whatever follows the
            // section (usually the next heading).
            text.push('\n');
            text.push_str(&body[end..]);
        }
    } else {
        if !body.trim().is_empty() {
            text.push_str(body.trim_end());
            text.push_str("\n\n");
        }
        let _ = write!(text, "## Comments\n\n{block}");
    }
    Ok(text)
}

/// The refusal for content in an existing `## Comments` section that the
/// reader does not consume: the add replaces the whole section with the
/// canonical block, so anything else would be dropped in silence.
/// The section admits one fenced YAML block, blank lines,
/// and the managed fold's own structural wrapper lines — never strays.
fn unmodelled_section() -> CommentError {
    CommentError::Malformed(
        "'## Comments' accepts only its fenced yaml block; move other content out of the section"
            .to_string(),
    )
}

/// Refuse content in the existing `## Comments` section that the reader
/// does not consume — the splice in [`comment_add`] replaces the whole
/// section, so any other line would vanish on the write.
fn check_section(body: &str, section: (usize, usize)) -> Result<(), CommentError> {
    let slice = &body[section.0..section.1];
    let content = slice.split_once('\n').map_or("", |(_, content)| content);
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

/// The byte range of the `## Comments` section (any level-2+ heading
/// titled exactly `Comments`), from the heading through the start of the
/// next same-or-higher-level heading.
fn comments_section(body: &str) -> Option<(usize, usize)> {
    parse::flat_headings(body).into_iter().find_map(|heading| {
        (heading.level >= 2 && heading.title == "Comments").then_some((heading.start, heading.end))
    })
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

/// The canonical fenced YAML block for a comment list.
///
/// Crate-visible so issue rendering ([`crate::issue::render_issue`])
/// emits the same canonical block for the `## Comments` section of an
/// issue document.
pub(crate) fn render_block(comments: &[DocComment]) -> String {
    let mut out = String::from("```yaml\n");
    for comment in comments {
        render_comment(comment, 0, &mut out);
    }
    out.push_str("```\n");
    out
}

/// Render one comment (or reply) at an indentation depth.
fn render_comment(comment: &DocComment, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}- id: \"{}\"", escape(&comment.id));
    let _ = writeln!(out, "{pad}  author: \"{}\"", escape(&comment.author));
    let _ = writeln!(out, "{pad}  at: \"{}\"", escape(&comment.at));
    let _ = writeln!(out, "{pad}  body: \"{}\"", escape(&comment.body));
    if !comment.replies.is_empty() {
        let _ = writeln!(out, "{pad}  replies:");
        for reply in &comment.replies {
            render_comment(reply, indent + 4, out);
        }
    }
}

/// Escape a value for a double-quoted YAML string: backslash, quote, and
/// the control escapes `serde_yaml` reads back.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}
