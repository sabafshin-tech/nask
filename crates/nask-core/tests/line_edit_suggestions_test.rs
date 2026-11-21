// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Closest-line suggestion tests: on `AnchorNotFound` /
//! `AmbiguousAnchor` the failure carries deterministic closest-line
//! candidates (top 1–2 by bounded Levenshtein similarity, with scores)
//! plus a recovery hint — advisory only, never applied.
//!
//! Contract under test:
//! - [`LineEditError::AnchorNotFound`] carries `suggestions`
//!   ([`LineCandidate`] rows: 1-based line, content, score in `[0, 1]`)
//!   and a skip `note`; [`LineEditError::AmbiguousAnchor`] keeps its
//!   exact candidates and names the disambiguation action.
//! - Deterministic scoring + ordering: higher similarity first, ties
//!   broken by ascending line number; zero-similarity lines are never
//!   suggested; repeated runs produce identical output.
//! - Size guard (≤1000 lines AND ≤100KB, plus the anchor's own
//!   ≤1000-char cap): beyond it the plain error carries the explicit
//!   "target too large for suggestions" note instead of unbounded work.
//! - Ambiguity scoring guard: `scored_candidates` is bounded on ALL
//!   axes too (anchor chars, candidate count, total candidate bytes);
//!   beyond any axis the structured block carries the same skip note
//!   instead of partial scoring, while within them the numbered
//!   candidates keep their scores.
//! - [`LineEditError::edit_failure_suggestion`] builds the structured
//!   SAFEdit-FAL feedback block (failed op + expected region +
//!   numbered candidates + next action) for both failure kinds and
//!   serializes stably.
//! - The exact-match success path is untouched.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::line_edit::{
    AMBIGUOUS_NEXT_ACTION, LineEditError, NOT_FOUND_NEXT_ACTION, SUGGESTIONS_SKIPPED_NOTE,
    resolve_line, resolve_line_tolerant,
};

// ---------------------------------------------------------------------------
// AnchorNotFound: closest-line suggestions
// ---------------------------------------------------------------------------

#[test]
fn near_miss_anchor_suggests_the_closest_line_with_score() {
    let text = "alpha line\nbravo line\ncharlie line\n";
    let error = resolve_line(text, Some("brvo line"), None).expect_err("typo must fail");
    match &error {
        LineEditError::AnchorNotFound {
            anchor,
            suggestions,
            note,
        } => {
            assert_eq!(anchor, "brvo line");
            assert!(note.is_none(), "small doc must not trip the size guard");
            // The typo'd target is the clear winner.
            assert!(!suggestions.is_empty(), "near-miss must carry suggestions");
            assert_eq!(suggestions[0].line, 2);
            assert_eq!(suggestions[0].content, "bravo line");
            assert!(
                (0.9..=1.0).contains(&suggestions[0].score),
                "one insertion over 11 chars ≈ 0.909: {}",
                suggestions[0].score
            );
            // Scores descend across the list.
            for pair in suggestions.windows(2) {
                assert!(
                    pair[0].score >= pair[1].score,
                    "suggestions must be best-first: {suggestions:?}"
                );
            }
        }
        other => panic!("expected AnchorNotFound with suggestions, got {other}"),
    }
}

#[test]
fn suggestions_are_bounded_to_two_candidates() {
    // Five lines all similar to the anchor: only the top two survive.
    let text = "alpha aa\nbravo aa\ncharlie aa\ndelta aa\necho aa\n";
    let error = resolve_line(text, Some("aal aa"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound { suggestions, .. } = &error else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert_eq!(suggestions.len(), 2, "top-2 only: {suggestions:?}");
}

#[test]
fn zero_similarity_lines_are_never_suggested() {
    let text = "a\nb\nc\n";
    let error = resolve_line(text, Some("zzzzzz"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        anchor: _,
        suggestions,
        note,
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert!(
        suggestions.is_empty(),
        "nothing shares a char: {suggestions:?}"
    );
    assert!(note.is_none(), "the guard did not trip: {note:?}");
}

#[test]
fn empty_document_suggests_nothing_and_notes_nothing() {
    let error = resolve_line("", Some("anything"), None).expect_err("empty doc");
    let LineEditError::AnchorNotFound {
        anchor: _,
        suggestions,
        note,
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert_eq!(suggestions.as_slice(), []);
    assert!(note.is_none());
}

#[test]
fn unicode_anchor_scores_over_chars() {
    let text = "gütentag\nhéllo wörld\n";
    let error = resolve_line(text, Some("héllo wörldd"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound { suggestions, .. } = &error else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert_eq!(suggestions[0].line, 2);
    assert_eq!(suggestions[0].content, "héllo wörld");
    assert!(
        (0.85..=1.0).contains(&suggestions[0].score),
        "char-counted similarity: {}",
        suggestions[0].score
    );
}

#[test]
fn equidistant_candidates_tie_break_by_ascending_line_number_deterministically() {
    // "aab" and "aac" are equidistant from "aad"; "zzz" is dissimilar.
    let text = "zzz\naab\naac\n";
    let first = resolve_line(text, Some("aad"), None).expect_err("must fail");
    let second = resolve_line(text, Some("aad"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        suggestions: left, ..
    } = &first
    else {
        panic!("expected AnchorNotFound, got {first}");
    };
    let LineEditError::AnchorNotFound {
        suggestions: right, ..
    } = &second
    else {
        panic!("expected AnchorNotFound, got {second}");
    };
    assert_eq!(left.len(), 2, "both ties suggested: {left:?}");
    assert_eq!(left[0].line, 2, "lower line wins the tie");
    assert_eq!(left[1].line, 3);
    // Bit-stable determinism across runs (scores compared via bits so
    // clippy::float_cmp stays out of the business of float equality).
    assert_eq!(left[0].score.to_bits(), right[0].score.to_bits());
    assert_eq!(left[1].score.to_bits(), right[1].score.to_bits());
    assert_eq!(
        (left[0].score.to_bits(), left[1].score.to_bits()),
        (right[0].score.to_bits(), right[1].score.to_bits())
    );
}

// ---------------------------------------------------------------------------
// Size guard: <=1000 lines AND <=100KB (and anchor <=1000 chars), else
// the explicit skip note
// ---------------------------------------------------------------------------

fn filler_doc(lines: usize, per_line: usize) -> String {
    (0..lines)
        .map(|i| {
            let mut line = format!("filler {i:04} ");
            while line.chars().count() < per_line {
                line.push('x');
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[test]
fn size_guard_allows_exactly_1000_lines() {
    let mut doc = filler_doc(999, 20);
    doc.push_str("target line here\n"); // 1000th line
    let error = resolve_line(&doc, Some("target line herre"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        anchor: _,
        suggestions,
        note,
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert!(note.is_none(), "1000 lines is within the guard: {note:?}");
    assert_eq!(suggestions.first().map(|c| c.line), Some(1000));
}

#[test]
fn size_guard_skips_suggestions_over_1000_lines_with_note() {
    let mut doc = filler_doc(1000, 20);
    doc.push_str("target line here\n"); // 1001st line
    assert!(doc.lines().count() >= 1001);
    let error = resolve_line(&doc, Some("target line herre"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        anchor,
        suggestions,
        note,
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert_eq!(anchor, "target line herre");
    assert!(suggestions.is_empty(), "no unbounded scan: {suggestions:?}");
    assert_eq!(*note, Some(SUGGESTIONS_SKIPPED_NOTE));
}

#[test]
fn size_guard_also_bounds_total_bytes_under_100k() {
    // Well under the line bound but over the byte bound: 500 lines x
    // 300 chars = ~150KB.
    let mut doc = filler_doc(499, 300);
    doc.push_str("needle in a big haystack\n"); // 500th line
    assert!(
        doc.len() > 100 * 1024,
        "byte guard precondition: {} bytes",
        doc.len()
    );
    let error = resolve_line(&doc, Some("needle in a big haystak"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        anchor: _,
        suggestions,
        note,
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert!(
        suggestions.is_empty(),
        "byte guard skips the scan: {suggestions:?}"
    );
    assert_eq!(*note, Some(SUGGESTIONS_SKIPPED_NOTE));
}

#[test]
fn size_guard_passes_docs_at_just_under_100k_bytes() {
    // ~400 lines x 240 chars = 96KB: within BOTH bounds, so the close
    // needle line IS suggested.
    let mut doc = filler_doc(399, 240);
    doc.push_str("needle in a big haystack\n"); // 400th line (~97KB)
    assert!(doc.len() <= 100 * 1024, "{} bytes", doc.len());
    let error = resolve_line(&doc, Some("needle in a big haystak"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        anchor: _,
        suggestions,
        note,
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert!(note.is_none(), "within the guard: {note:?}");
    assert_eq!(suggestions.first().map(|c| c.line), Some(400));
}

#[test]
fn size_guard_also_bounds_the_anchor_length_with_note() {
    // The guard covers the ANCHOR axis too. An anchor beyond the
    // tolerant cap (>1000 chars) never pays a scoring sweep — the scan
    // skips straight to the explicit note instead of scoring every line
    // against an oversized key.
    let text = "yyy alpha\nyyy bravo\nyyy charlie\n";
    let anchor = format!("zzz{}", "y".repeat(999)); // 1002 chars
    assert!(anchor.chars().count() > 1000);
    let error = resolve_line(text, Some(&anchor), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        suggestions, note, ..
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert!(
        suggestions.is_empty(),
        "oversized anchors are never scored: {suggestions:?}"
    );
    assert_eq!(*note, Some(SUGGESTIONS_SKIPPED_NOTE));
}

#[test]
fn size_guard_passes_docs_at_exactly_100k_bytes() {
    // Boundary pin: the byte guard trips on `>`, so a doc at exactly
    // 100 * 1024 bytes is still within BOTH bounds and gets its
    // suggestions computed.
    let needle = "needle in a big haystack\n";
    let base = filler_doc(998, 20);
    let pad_total = 100 * 1024 - base.len() - needle.len();
    assert!(pad_total > 0);
    // Spread the padding evenly across the filler lines so no single
    // line balloons (keeps the scan itself cheap and representative).
    let per = pad_total / 998;
    let rem = pad_total % 998;
    let mut doc = String::with_capacity(100 * 1024);
    for i in 0..998 {
        let mut line = format!("filler {i:04} ");
        while line.chars().count() < 20 + per {
            line.push('x');
        }
        if i < rem {
            line.push('x');
        }
        doc.push_str(&line);
        doc.push('\n');
    }
    doc.push_str(needle);
    assert_eq!(doc.len(), 100 * 1024, "boundary precondition");
    assert!(doc.lines().count() <= 1000);

    let error = resolve_line(&doc, Some("needle in a big haystak"), None).expect_err("must fail");
    let LineEditError::AnchorNotFound {
        suggestions, note, ..
    } = &error
    else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert!(
        note.is_none(),
        "exactly at the byte bound must not trip the guard: {note:?}"
    );
    assert_eq!(suggestions.first().map(|c| c.line), Some(999));
}

// ---------------------------------------------------------------------------
// Ambiguity scoring guard: scored_candidates is bounded on ALL axes —
// anchor chars, candidate count, total candidate bytes — and beyond any
// axis the structured block carries the skip note instead of partial
// scoring. Ambiguity errors are constructed BEFORE any bounds gate, so
// the guard lives where the scoring happens.
// ---------------------------------------------------------------------------

fn ambiguous_error_for(anchor: &str) -> LineEditError {
    let text = format!("{anchor}\n{anchor}\n");
    let error = resolve_line(&text, Some(anchor), None).expect_err("must be ambiguous");
    assert!(
        matches!(&error, LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 2),
        "expected a 2-candidate AmbiguousAnchor, got {error}"
    );
    error
}

#[test]
fn ambiguity_guard_skips_scoring_when_the_anchor_exceeds_the_char_cap() {
    // Mirror of size_guard_also_bounds_the_anchor_length_with_note on
    // the ambiguity axis: an oversized anchor that IS ambiguous (it
    // matches two lines through the unbounded strict seam) must never
    // pay the Levenshtein scoring sweep — the structured block carries
    // the skip note instead of scores.
    let anchor = format!("alpha{}", "y".repeat(999)); // 1004 chars > cap
    let error = ambiguous_error_for(&anchor);
    let block = error
        .edit_failure_suggestion("remove")
        .expect("anchor failures carry the block");
    assert!(
        block.candidates.is_empty(),
        "oversized anchors are never scored: {:?}",
        block.candidates
    );
    assert_eq!(block.note, Some(SUGGESTIONS_SKIPPED_NOTE));
    // The recovery contract is otherwise unchanged.
    assert_eq!(block.next_action, AMBIGUOUS_NEXT_ACTION);
}

#[test]
fn oversized_ambiguous_anchor_fails_fast_before_any_scoring_sweep() {
    // Repro shape: a ~10,000-char payload planted on two lines,
    // addressed by its 9,999-char prefix (a real substring, so the
    // failure IS ambiguous — without the guard, the scorer would pay
    // ~2×10^8 DP cells (~seconds, debug) at RENDER time; reachable from
    // every doc_line_* MCP tool call, stackable under rmcp's concurrent
    // dispatch).
    let payload = "q".repeat(10_000);
    let anchor = &payload[..9_999];
    let text = format!("{payload}\n{payload}\n");
    let error = resolve_line(&text, Some(anchor), None).expect_err("must be ambiguous");
    assert!(
        matches!(&error, LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 2),
        "expected a 2-candidate AmbiguousAnchor, got {error}"
    );
    let started = std::time::Instant::now();
    let block = error
        .edit_failure_suggestion("remove")
        .expect("anchor failures carry the block");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "the ambiguity guard must precede any scoring sweep: {elapsed:?}"
    );
    assert!(
        block.candidates.is_empty(),
        "no partial scoring beyond the guard: {:?}",
        block.candidates
    );
    assert_eq!(block.note, Some(SUGGESTIONS_SKIPPED_NOTE));
}

#[test]
fn ambiguity_guard_skips_scoring_when_candidate_bytes_exceed_the_budget() {
    // The secondary instance: an in-bounds (≤1000-char) anchor whose
    // matched CONTENTS are pathological — check_tolerant_bounds has no
    // document-byte axis, so huge lines reach the scorer. Two ~60KB
    // lines matching one 900-char anchor exceed the total-bytes budget:
    // skip note, no sweep.
    let anchor = "q".repeat(900);
    let line = format!("{}{}", anchor, "x".repeat(60 * 1024));
    let text = format!("{line}\n{line}\n");
    let error = resolve_line(&text, Some(&anchor), None).expect_err("must be ambiguous");
    assert!(
        matches!(&error, LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 2),
        "expected a 2-candidate AmbiguousAnchor, got {error}"
    );
    let block = error
        .edit_failure_suggestion("remove")
        .expect("anchor failures carry the block");
    assert!(
        block.candidates.is_empty(),
        "over-budget candidate bytes are never scored: {:?}",
        block.candidates
    );
    assert_eq!(block.note, Some(SUGGESTIONS_SKIPPED_NOTE));
}

#[test]
fn ambiguity_guard_skips_scoring_over_the_candidate_count_cap() {
    // Candidates are document lines: more matching lines than the
    // document axis allows (1001 via the unbounded strict seam) skips
    // scoring wholesale — same line-count axis as the not-found sweep.
    let text = "xx\n".repeat(1001);
    let error = resolve_line(&text, Some("xx"), None).expect_err("must be ambiguous");
    assert!(
        matches!(&error, LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 1001),
        "expected 1001 candidates, got {error}"
    );
    let block = error
        .edit_failure_suggestion("remove")
        .expect("anchor failures carry the block");
    assert!(
        block.candidates.is_empty(),
        "over-count candidates are never scored: {:?}",
        block.candidates
    );
    assert_eq!(block.note, Some(SUGGESTIONS_SKIPPED_NOTE));
}

#[test]
fn ambiguity_at_the_char_cap_still_scores_every_candidate() {
    // Boundary pin: exactly 1,000 anchor chars is WITHIN the cap (`>`
    // trips), so both candidates keep their real similarity scores.
    let anchor = "a".repeat(1000);
    let error = ambiguous_error_for(&anchor);
    let block = error
        .edit_failure_suggestion("remove")
        .expect("anchor failures carry the block");
    assert_eq!(block.candidates.len(), 2, "{:?}", block.candidates);
    assert_eq!(block.note, None);
    for candidate in &block.candidates {
        assert!(
            (0.99..=1.0).contains(&candidate.score),
            "identical content scores ≈1: {}",
            candidate.score
        );
    }
}

#[test]
fn ambiguity_at_exactly_the_byte_budget_still_scores() {
    // Boundary pin: two matched lines totaling exactly 100KiB sit
    // WITHIN the total-bytes budget (`>` trips) and keep their scores.
    // The 1,000-char anchor stays at its own cap; the pathological part
    // is the candidate CONTENT alone.
    let anchor = "q".repeat(1000);
    let pad = (100 * 1024) / 2 - anchor.len();
    let line = format!("{}{}", anchor, "x".repeat(pad));
    assert_eq!(line.len(), 50 * 1024, "half the budget per line");
    let text = format!("{line}\n{line}\n");
    let error = resolve_line(&text, Some(anchor.as_str()), None).expect_err("must be ambiguous");
    assert!(
        matches!(&error, LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 2),
        "expected a 2-candidate AmbiguousAnchor, got {error}"
    );
    let block = error
        .edit_failure_suggestion("replace")
        .expect("anchor failures carry the block");
    assert_eq!(block.candidates.len(), 2, "{:?}", block.candidates);
    assert_eq!(block.note, None);
}

// ---------------------------------------------------------------------------
// Display: human-readable candidates + recovery hint
// ---------------------------------------------------------------------------

#[test]
fn display_renders_closest_lines_and_next_action() {
    let text = "alpha line\nbravo line\ncharlie line\n";
    let message = resolve_line(text, Some("brvo line"), None)
        .expect_err("must fail")
        .to_string();
    assert!(message.contains("matches no line"), "{message}");
    assert!(message.contains("line 2"), "{message}");
    assert!(message.contains("bravo line"), "{message}");
    assert!(message.contains("pass --line N"), "{message}");
}

#[test]
fn display_renders_the_size_guard_note() {
    // A typo'd anchor matches nothing; the oversized doc trips the guard
    // instead of computing suggestions.
    let doc = filler_doc(1001, 10);
    let message = resolve_line(&doc, Some("filr 0001"), None)
        .expect_err("must fail")
        .to_string();
    assert!(message.contains("too large"), "{message}");
    assert!(!message.contains("(similarity"), "{message}");
}

// ---------------------------------------------------------------------------
// AmbiguousAnchor: numbered candidates + disambiguation action
// ---------------------------------------------------------------------------

#[test]
fn ambiguous_anchor_keeps_exact_candidates_and_names_the_action() {
    let text = "alpha one\nalpha two\nalpha three\n";
    let error = resolve_line(text, Some("alpha"), None).expect_err("must fail");
    let LineEditError::AmbiguousAnchor {
        anchor,
        candidates,
        hint,
    } = &error
    else {
        panic!("expected AmbiguousAnchor, got {error}");
    };
    assert_eq!(anchor, "alpha");
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].line, 1);
    assert_eq!(candidates[0].content, "alpha one");
    assert_eq!(hint, &AMBIGUOUS_NEXT_ACTION);
    let message = error.to_string();
    assert!(message.contains("disambiguate"), "{message}");
    assert!(message.contains("--line"), "{message}");
}

// ---------------------------------------------------------------------------
// Structured FAL feedback block (SAFEdit shape)
// ---------------------------------------------------------------------------

#[test]
fn edit_failure_suggestion_builds_fal_block_for_not_found() {
    let text = "alpha line\nbravo line\n";
    let error = resolve_line(text, Some("brvo line"), None).expect_err("must fail");
    let block = error
        .edit_failure_suggestion("replace")
        .expect("anchor failures carry the block");
    assert_eq!(block.operation, "replace");
    assert!(
        block.expected_region.contains("brvo line"),
        "expected region echoes the anchor: {}",
        block.expected_region
    );
    assert_eq!(block.next_action, NOT_FOUND_NEXT_ACTION);
    assert!(block.note.is_none());
    // The typo'd target leads; the other lines may trail with their own
    // positive scores, best-first.
    assert_ne!(
        block.candidates,
        [] as [nask_core::line_edit::LineCandidate; 0]
    );
    assert_eq!(block.candidates[0].line, 2);
    assert_eq!(block.candidates[0].content, "bravo line");
    for pair in block.candidates.windows(2) {
        assert!(
            pair[0].score >= pair[1].score,
            "candidates best-first: {:?}",
            block.candidates
        );
    }
    // Stable JSON serialization.
    let json = serde_json::to_value(&block).unwrap();
    assert_eq!(json["operation"], "replace");
    assert_eq!(json["candidates"][0]["line"], 2);
    assert_eq!(json["candidates"][0]["content"], "bravo line");
    assert!(
        json["next_action"].as_str().unwrap().contains("--line N"),
        "{json}"
    );
}

#[test]
fn edit_failure_suggestion_builds_fal_block_for_ambiguous_with_scores() {
    let text = "alpha one\nalpha two\n";
    let error = resolve_line(text, Some("alpha"), None).expect_err("must fail");
    let block = error
        .edit_failure_suggestion("remove")
        .expect("anchor failures carry the block");
    assert_eq!(block.operation, "remove");
    assert_eq!(block.next_action, AMBIGUOUS_NEXT_ACTION);
    // The exact matches surface as numbered candidates with their real
    // similarity scores (document order).
    assert_eq!(block.candidates.len(), 2);
    assert_eq!(block.candidates[0].line, 1);
    assert_eq!(block.candidates[0].content, "alpha one");
    assert_eq!(block.candidates[1].line, 2);
    for candidate in &block.candidates {
        assert!(
            (0.0..=1.0).contains(&candidate.score),
            "score in range: {}",
            candidate.score
        );
    }
}

#[test]
fn edit_failure_suggestion_is_none_for_other_errors() {
    let error = resolve_line("a\nb\n", None, Some(9)).expect_err("out of range");
    assert!(
        error.edit_failure_suggestion("insert").is_none(),
        "only anchor-resolution failures carry the block"
    );
}

// ---------------------------------------------------------------------------
// The exact-match success path is untouched
// ---------------------------------------------------------------------------

#[test]
fn exact_match_still_resolves_untouched() {
    let text = "alpha line\nbravo line\ncharlie line\n";
    assert_eq!(resolve_line(text, Some("bravo line"), None), Ok(2));
    // And an exact hit never produces an error carrying suggestions.
}

// ---------------------------------------------------------------------------
// Pathological-input budget tests: the fuzzy matcher must RETURN within
// a wall-clock budget on pathological inputs — a hung MCP tool is worse
// than a failed one. The size guards cap the DP worst case at ≤1000
// anchor chars × ≤100KiB document (≈10^8 cells, tens of ms); the caps
// below are deliberately ~30× that worst case to stay flake-free on CI
// hardware while still catching a regression to super-linear (or
// unbounded) behavior. Each test measures with `Instant` and panics on
// overshoot.
// ---------------------------------------------------------------------------

fn elapsed_ms(start: std::time::Instant) -> u128 {
    start.elapsed().as_millis()
}

/// A single 100k-char line: fuzzy-miss resolution must NOT hang (the size
/// guard skips the scoring sweep and fails fast with the skip note).
#[test]
fn single_100k_char_line_resolves_within_budget() {
    let mut doc = String::with_capacity(110_000 + 64);
    doc.push_str("prefix-");
    doc.push_str(&"x".repeat(110_000));
    doc.push('\n');
    assert!(
        doc.len() > 100 * 1024,
        "doc must exceed the 100KiB byte guard"
    );

    let start = std::time::Instant::now();
    let error = resolve_line(&doc, Some("prefix-xxxxxxy"), None).expect_err("miss must fail");
    let elapsed = elapsed_ms(start);

    // The byte guard path carries the explicit skip note, not a hang.
    let LineEditError::AnchorNotFound { note, .. } = &error else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert_eq!(note.as_deref(), Some(SUGGESTIONS_SKIPPED_NOTE));
    assert!(
        elapsed < 1_500,
        "100k-char line fuzzy miss took {elapsed}ms (budget 1500ms)"
    );
}

/// A 10k-line document: both the exact-hit path and the fuzzy-miss path must
/// complete within budget (the line guard trips suggestions, but resolution
/// and the early-exit anchor scan must not degrade super-linearly).
#[test]
fn ten_thousand_line_doc_resolves_within_budget() {
    let mut doc = String::new();
    for i in 0..10_000 {
        use std::fmt::Write as _;
        writeln!(&mut doc, "filler line {i:05}").unwrap();
    }
    let line_count = doc.matches('\n').count();
    assert!(line_count > 1000, "must exceed the 1000-line guard");

    // Exact hit at the end of a 10k-line doc resolves promptly.
    let start = std::time::Instant::now();
    let resolved =
        resolve_line(&doc, Some("filler line 09999"), None).expect("exact line must resolve");
    let elapsed = elapsed_ms(start);
    assert_eq!(resolved, 10_000);
    assert!(
        elapsed < 1_500,
        "10k-line exact resolve took {elapsed}ms (budget 1500ms)"
    );

    // Fuzzy miss fails fast with the skip note (no scoring sweep over 10k lines).
    let start = std::time::Instant::now();
    let error = resolve_line(&doc, Some("fillsr line 09999"), None).expect_err("miss must fail");
    let elapsed = elapsed_ms(start);
    let LineEditError::AnchorNotFound { note, .. } = &error else {
        panic!("expected AnchorNotFound, got {error}");
    };
    assert_eq!(note.as_deref(), Some(SUGGESTIONS_SKIPPED_NOTE));
    assert!(
        elapsed < 1_500,
        "10k-line fuzzy miss took {elapsed}ms (budget 1500ms)"
    );
}

/// The worst in-guard case (just under both caps: ~990 lines × ~100 chars
/// each, ~99KiB) exercises the bounded DP the guards ALLOW — it must still
/// complete within budget (the accepted ≤10^8-cell envelope).
#[test]
fn near_threshold_within_guard_dp_completes_within_budget() {
    let doc = filler_doc(990, 100); // ~99 KiB
    assert!(doc.len() < 100 * 1024, "must stay under the byte guard");

    // A similarity-tier match near the threshold pays the DP sweep; budget it.
    let start = std::time::Instant::now();
    let result = resolve_line(&doc, Some("filler 0989 xxxyy"), None);
    let elapsed = elapsed_ms(start);
    match result {
        Ok(line) => assert!((1..=990).contains(&line), "resolved {line}"),
        Err(LineEditError::AnchorNotFound { note, .. }) => {
            // A miss is fine — the point is it returns within budget.
            assert!(
                note.is_none(),
                "in-guard doc must not trip the size guard: {note:?}"
            );
        }
        Err(other) => panic!("unexpected {other}"),
    }
    assert!(
        elapsed < 1_500,
        "in-guard DP sweep took {elapsed}ms (budget 1500ms)"
    );
}

/// An oversized anchor (>1000 chars) fails fast regardless of document size —
/// the tolerant entry refuses before any scoring work.
#[test]
fn oversized_anchor_fails_fast_within_budget() {
    let doc = "target line\n";
    let anchor = "a".repeat(1_100);
    assert!(anchor.chars().count() > 1000, "anchor must exceed the cap");

    let start = std::time::Instant::now();
    let error = resolve_line_tolerant(doc, Some(&anchor), None).expect_err("must fail");
    let elapsed = elapsed_ms(start);

    // The tolerant entry refuses loudly with AnchorOutOfBounds (never a
    // silent fallback and never a scoring sweep over 1100 chars).
    assert!(
        matches!(
            &error,
            LineEditError::AnchorOutOfBounds { limit_kind, .. }
                if matches!(limit_kind, nask_core::line_edit::LimitKind::AnchorTooLong)
        ),
        "expected AnchorOutOfBounds(AnchorTooLong), got {error}"
    );
    assert!(
        elapsed < 500,
        "oversized anchor took {elapsed}ms (budget 500ms)"
    );
}
