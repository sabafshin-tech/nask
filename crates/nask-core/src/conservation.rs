// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The produced-text conservation guard: a write invariant over the
//! bytes a mutation produced, independent of any lint rule.
//!
//! A mutation that applies is permitted to change the regions its
//! operations addressed; outside them the transform must conserve the
//! input's structure. Three checks enforce that, each a hard refusal by
//! attribution (the transform diverged from its input):
//!
//! 1. the produced text must not leave a code fence open at the end
//!    when the input did not (an opener inside the MANAGED `## Comments`
//!    span is tolerated: verbatim bodies may carry unpaired fences);
//! 2. a managed `## History` tail present in the input must stay
//!    visible outside code fences in the output;
//! 3. a heading present in the input must survive in the output — by
//!    level and title — unless it lies inside a byte span an operation
//!    replaced or its section was explicitly addressed.
//!
//! The guard replaces the incidental role the markdown-lint write gate
//! played for the render-side loss class: it tests the output against
//! the input rather than against a rule set, so it holds in both write
//! modes and for every target kind.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::edit_ops::SpanOwnership;

/// One produced-text refusal: the transform diverged from its input.
/// `span` scopes the comments-span tolerance (check 1): only a managed
/// span tolerates an open fence at EOF whose opener sits inside it.
pub(crate) fn check_produced_text(
    before: &str,
    after: &str,
    addressed_spans: &[Range<usize>],
    addressed_titles: &[String],
    span: SpanOwnership,
) -> Result<(), String> {
    if before == after {
        return Ok(());
    }
    // 1. No new open fence at the end of the text. On a managed span an
    //    open fence whose opener lies inside the `## Comments` span is
    //    legal comment content — any fence marker is legal in a body,
    //    paired or unpaired — so it is not structural divergence. The
    //    tolerance stays managed-kind scoped: a kind that owns no
    //    managed span (plain Markdown) has no verbatim thread, so its
    //    user `## Comments` region grants no tolerance.
    let span_tolerates_open_fence = span == SpanOwnership::Managed
        && open_fence_start(after).is_some_and(|opener| inside_comments_span(after, opener));
    if open_fence_at_eof(before).is_none()
        && let Some((marker, length)) = open_fence_at_eof(after)
        && !span_tolerates_open_fence
    {
        return Err(format!(
            "the transform diverged from its input: the produced text ends inside an open \
             code fence ('{marker}' run of {length})"
        ));
    }
    // 2. A managed History tail must stay fence-visible.
    let before_markers = managed_markers(before);
    if before_markers.contains("History") && !managed_markers(after).contains("History") {
        return Err(
            "the transform diverged from its input: the managed `## History` tail is not \
             visible outside code fences in the produced text"
                .to_string(),
        );
    }
    // 3. Heading conservation outside the addressed regions.
    let after_titles: BTreeSet<(u8, String)> = crate::parse::flat_headings(after)
        .into_iter()
        .map(|heading| (heading.level, heading.title))
        .collect();
    let addressed: BTreeSet<&str> = addressed_titles.iter().map(String::as_str).collect();
    for heading in crate::parse::flat_headings(before) {
        if is_managed_title(heading.level, &heading.title) {
            continue;
        }
        if addressed_spans
            .iter()
            .any(|span| span.contains(&heading.start))
        {
            continue;
        }
        if addressed.contains(heading.title.as_str()) {
            continue;
        }
        if !after_titles.contains(&(heading.level, heading.title.clone())) {
            return Err(format!(
                "the transform diverged from its input: the produced text dropped the heading \
                 `{}` (level {}) the mutation was not asked to remove",
                heading.title, heading.level
            ));
        }
    }
    Ok(())
}

/// Whether a heading title is the managed tail's own (never user content
/// in the compared set; the tail regenerates).
fn is_managed_title(level: u8, title: &str) -> bool {
    level >= 2 && matches!(title, "History" | "Comments")
}

/// The managed-tail markers visible outside code fences.
fn managed_markers(text: &str) -> BTreeSet<&'static str> {
    let fenced = fenced_ranges(text);
    let mut markers = BTreeSet::new();
    for heading in crate::parse::flat_headings(text) {
        if is_managed_title(heading.level, &heading.title) {
            markers.insert(if heading.title == "History" {
                "History"
            } else {
                "Comments"
            });
        }
    }
    for (name, needle) in [
        ("History", "<summary>History"),
        ("Comments", "<summary>Comments"),
    ] {
        // The folded tail's summary clause, when it sits outside a fence:
        // a quoted example inside a fence is content, not the tail.
        if text
            .match_indices(needle)
            .any(|(offset, _)| !inside_fenced(offset, &fenced))
        {
            markers.insert(name);
        }
    }
    markers
}

/// Whether a byte position lies inside a fenced code block.
fn inside_fenced(position: usize, fenced: &[Range<usize>]) -> bool {
    fenced.iter().any(|range| range.contains(&position))
}

/// The byte ranges of fenced code blocks (delimiters and content).
fn fenced_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut open: Option<(char, usize, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start_matches([' ', '\t']);
        let Some((marker, length)) = fence_run(trimmed) else {
            continue;
        };
        match open {
            None => open = Some((marker, length, line_start)),
            Some((open_marker, open_length, open_start)) => {
                let rest = &trimmed[length..];
                if marker == open_marker && length >= open_length && rest.trim().is_empty() {
                    ranges.push(open_start..offset);
                    open = None;
                }
            }
        }
    }
    if let Some((_, _, open_start)) = open {
        ranges.push(open_start..text.len());
    }
    ranges
}

/// The fence state at the end of the text: `Some((marker, length))` when
/// a fence opened and never closed.
fn open_fence_at_eof(text: &str) -> Option<(char, usize)> {
    let mut open: Option<(char, usize)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let Some((marker, length)) = fence_run(trimmed) else {
            continue;
        };
        match open {
            None => open = Some((marker, length)),
            Some((open_marker, open_length)) => {
                // A closing fence is the same marker character, at least
                // as long as the opener, and carries no info string.
                let rest = &trimmed[length..];
                if marker == open_marker && length >= open_length && rest.trim().is_empty() {
                    open = None;
                }
            }
        }
    }
    open
}

/// The byte offset of the opener line of the fence that never closes at
/// the end of `text`, when one exists (the last fenced range reaching the
/// end of the text).
fn open_fence_start(text: &str) -> Option<usize> {
    fenced_ranges(text)
        .last()
        .filter(|range| range.end == text.len())
        .map(|range| range.start)
}

/// Whether `offset` lies inside the target's managed `## Comments` span —
/// the section whose verbatim bodies may legally carry any fence marker.
/// Consulted only under [`SpanOwnership::Managed`]: the tolerance it
/// grants is kind-scoped at the guard above.
fn inside_comments_span(text: &str, offset: usize) -> bool {
    crate::comment::comments_span(text).is_some_and(|(start, end)| offset >= start && offset < end)
}

/// The leading fence run of a line: `(marker, run length)` when the line
/// starts with three or more backticks or tildes.
fn fence_run(line: &str) -> Option<(char, usize)> {
    let marker = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let length = line.chars().take_while(|c| *c == marker).count();
    (length >= 3).then_some((marker, length))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)] // tests unwrap freely

    use super::check_produced_text;
    use crate::edit_ops::SpanOwnership;

    fn refused(before: &str, after: &str) -> String {
        check_produced_text(before, after, &[], &[], SpanOwnership::Managed)
            .expect_err("the guard must refuse")
    }

    #[test]
    fn identical_text_conserves() {
        let text = "---\nid: NASK-aaaaaa\n---\n\n# Doc\n\n## Summary\n\nbody\n";
        check_produced_text(text, text, &[], &[], SpanOwnership::Managed)
            .expect("an untouched text conserves");
    }

    #[test]
    fn an_unrelated_body_edit_conserves() {
        let before = "---\nid: NASK-aaaaaa\n---\n\n# Doc\n\n## Summary\n\nbody\n";
        let after = "---\nid: NASK-aaaaaa\n---\n\n# Doc\n\n## Summary\n\nchanged body\n";
        check_produced_text(before, after, &[], &[], SpanOwnership::Managed)
            .expect("a body edit conserves the headings");
    }

    #[test]
    fn a_fence_left_open_at_eof_is_refused() {
        let before = "# Doc\n\n```rust\ncode\n```\n\ntail\n";
        let after = "# Doc\n\n```rust\ncode\n\ntail\n";
        let error = refused(before, after);
        assert!(
            error.contains("open") && error.contains("fence"),
            "names the class: {error}"
        );
    }

    #[test]
    fn an_input_already_open_at_eof_is_not_re_attributed() {
        let before = "# Doc\n\n```rust\ncode\n";
        let after = "# Doc\n\n```rust\nlonger code\n";
        check_produced_text(before, after, &[], &[], SpanOwnership::Managed)
            .expect("pre-existing damage is not the transform's");
    }

    #[test]
    fn fencing_the_managed_history_tail_is_refused() {
        let before = "# Doc\n\n## Summary\n\nbody\n\n## History\n\n- entry\n";
        let after = "# Doc\n\n```text\n## Summary\n\nbody\n\n## History\n\n- entry\n```\n";
        let error = refused(before, after);
        assert!(error.contains("History"), "names the lost tail: {error}");
    }

    #[test]
    fn dropping_an_unaddressed_heading_is_refused() {
        let before = "# Doc\n\n## Summary\n\nbody\n\n## Context\n\nctx\n";
        let after = "# Doc\n\n## Summary\n\nbody\n";
        let error = refused(before, after);
        assert!(
            error.contains("dropped the heading") && error.contains("Context"),
            "names the dropped heading: {error}"
        );
    }

    #[test]
    fn a_heading_inside_an_addressed_span_may_go() {
        let before = "# Doc\n\n## Summary\n\nbody\n\n## Context\n\nctx\n";
        let after = "# Doc\n\n## Summary\n\nbody\n";
        let span = before.find("## Context").expect("span")..before.len();
        check_produced_text(before, after, &[span], &[], SpanOwnership::Managed)
            .expect("an addressed span owns its headings");
    }

    #[test]
    fn a_heading_addressed_by_title_may_go() {
        let before = "# Doc\n\n## Summary\n\nbody\n\n## Context\n\nctx\n";
        let after = "# Doc\n\n## Summary\n\nbody\n";
        check_produced_text(
            before,
            after,
            &[],
            &["Context".to_string()],
            SpanOwnership::Managed,
        )
        .expect("an addressed title owns its section");
    }

    #[test]
    fn adding_a_heading_is_never_a_violation() {
        let before = "# Doc\n\n## Summary\n\nbody\n";
        let after = "# Doc\n\n## Summary\n\nbody\n\n## Extra\n\nmore\n";
        check_produced_text(before, after, &[], &[], SpanOwnership::Managed)
            .expect("additions conserve");
    }

    #[test]
    fn the_span_tolerance_for_an_open_fence_is_managed_only() {
        // A plain target owns no managed span: a user `## Comments`
        // heading grants no tolerance, so a transform that ends inside an
        // open fence is refused there like anywhere else.
        let before = "# Notes\n\n## Comments\n\nuser text\n";
        let after = "# Notes\n\n## Comments\n\nuser text\n```\n";
        let error = check_produced_text(before, after, &[], &[], SpanOwnership::Unowned)
            .expect_err("a plain target gets no span tolerance");
        assert!(error.contains("open"), "names the class: {error}");

        // The managed span keeps the tolerance: an unpaired fence in a
        // verbatim comment body is legal content.
        check_produced_text(before, after, &[], &[], SpanOwnership::Managed)
            .expect("the managed span tolerates an unpaired fence");
    }

    #[test]
    fn a_comment_body_heading_change_inside_its_addressed_span_conserves() {
        let attribution = "Alice <alice@example.com>, 2026-08-06T18:17:53Z";
        let before = format!(
            "## Comments\n\n### comment-c1\n\n{attribution}\n\n## Probe heading\n\nBody.\n"
        );
        let after = format!(
            "## Comments\n\n### comment-c1\n\n{attribution}\n\n### Probe heading\n\nBody.\n"
        );
        let span = crate::comment::comment_body_span(&before, "c1").expect("c1 body span");
        assert!(
            before[span.clone()].contains("## Probe heading"),
            "the body heading lies inside the addressed span"
        );
        check_produced_text(&before, &after, &[span], &[], SpanOwnership::Managed)
            .expect("a heading inside its addressed comment body may change level");
    }

    #[test]
    fn a_heading_change_outside_the_addressed_comment_body_span_is_refused() {
        let alice = "Alice <alice@example.com>, 2026-08-06T18:17:53Z";
        let bob = "Bob <bob@example.com>, 2026-08-06T18:18:00Z";
        let before = format!(
            "## Comments\n\n### comment-c1\n\n{alice}\n\nParent body.\n\n\
             #### comment-c1-r1\n\n{bob}\n\n## Reply heading\n\nReply body.\n"
        );
        let after = format!(
            "## Comments\n\n### comment-c1\n\n{alice}\n\nParent body.\n\n\
             #### comment-c1-r1\n\n{bob}\n\n### Reply heading\n\nReply body.\n"
        );
        let span = crate::comment::comment_body_span(&before, "c1").expect("c1 body span");
        assert!(
            !before[span.clone()].contains("Reply heading"),
            "the reply heading is outside the parent body span"
        );
        let error = check_produced_text(&before, &after, &[span], &[], SpanOwnership::Managed)
            .expect_err("a heading outside the addressed comment body span stays conserved");
        assert!(
            error.contains("Reply heading"),
            "the refusal names the dropped heading: {error}"
        );
    }
}
