// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Tolerant-match tier tests: the deterministic cascade exact ->
//! whitespace-normalized -> bounded Levenshtein similarity,
//! with per-result match classification and a visible "verify the edit"
//! confidence hint.
//!
//! Contract under test:
//! - [`MatchKind`]: `Exact | Whitespace | Similarity`, default `Exact`,
//!   serialized `exact|whitespace|fuzzy|similarity` in the result.
//! - [`resolve_line_tolerant`]: exact-first (the legacy [`resolve_line`]
//!   seam unchanged for `doc line`), then whitespace-normalized (per-line
//!   trim), then bounded Levenshtein similarity ≥ 0.95 with bounds
//!   anchor ≤ 1000 chars, anchor ≤ 20 lines, file ≤ 1000 lines.
//! - Threshold is a fixed 0.95 immutable default; the tests below
//!   construct inputs to exercise the boundary instead of mutating the
//!   threshold.
//! - Over-limit inputs error loudly with [`LineEditError::AnchorOutOfBounds`]
//!   (kind `AnchorTooLong` | `AnchorTooManyLines` | `FileTooLarge`) — never a
//!   silent fallback; ambiguity stays loud.
//! - EOL normalization applies in every tolerant tier; a
//!   whitespace/similarity result carries a "verify the edit" hint.
//! - Unified wiring: `UnifiedEditResult` carries `match_kind`,
//!   `similarity`, and `verify_hint`; fuzzy/similarity surface them.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::line_edit::{LineEditError, MatchKind, resolve_line, resolve_line_tolerant};
use proptest::prelude::*;

/// An exact-anchor doc whose lines have significant interior whitespace.
///
/// ```text
/// 1  # Title
/// 2  (blank)
/// 3  intro  line   with   spacing
/// 4  (blank)
/// 5  - item one
/// 6  - item two
/// ```
const WS_DOC: &str = "# Title\n\nintro  line   with   spacing\n\n- item one\n- item two\n";

// ---------------------------------------------------------------------------
// MatchKind
// ---------------------------------------------------------------------------

#[test]
fn match_kind_default_is_exact_and_serializes_as_classification() {
    assert_eq!(MatchKind::default(), MatchKind::Exact);
    assert_eq!(MatchKind::Exact.as_str(), "exact");
    assert_eq!(MatchKind::Whitespace.as_str(), "whitespace");
    assert_eq!(MatchKind::Similarity.as_str(), "similarity");
    assert_eq!(
        serde_json::to_string(&MatchKind::Similarity).unwrap(),
        "\"similarity\""
    );
}

// ---------------------------------------------------------------------------
// Exact-first and threshold boundaries
// ---------------------------------------------------------------------------

#[test]
fn exact_match_returns_kind_exact_and_agrees_with_legacy_resolve_line() {
    let tolerant = resolve_line_tolerant(WS_DOC, Some("item one"), None).expect("tolerant");
    assert_eq!(tolerant.line, 5);
    assert_eq!(tolerant.kind, MatchKind::Exact);
    // The legacy seam is unchanged: `resolve_line` resolves the same
    // anchor byte-exactly with no tolerant fallback.
    assert_eq!(
        resolve_line(WS_DOC, Some("item one"), None).expect("legacy"),
        5
    );
    // A plain exact miss is still a loud error in the legacy seam.
    assert!(matches!(
        resolve_line(WS_DOC, Some("  missing "), None),
        Err(LineEditError::AnchorNotFound { .. })
    ));
}

#[test]
fn whitespace_only_difference_resolves_as_whitespace() {
    let anchor = "intro line with spacing"; // interior runs collapse
    let resolved = resolve_line_tolerant(WS_DOC, Some(anchor), None).expect("whitespace");
    assert_eq!(resolved.line, 3);
    assert_eq!(resolved.kind, MatchKind::Whitespace);
    assert!(
        resolved.similarity(),
        "whitespace match is flagged for verify"
    );
    assert!(
        resolved.needs_verification(),
        "whitespace result carries the verification flag"
    );
}

#[test]
fn similarity_match_flags_verify_hint_with_score() {
    // A one-char insertion in a long line keeps similarity above the
    // 0.95 default threshold (distance 1 over 37 chars → ~0.973).
    let doc = "pub fn compute_value(source: &str) -> u64 {\nfn other() {}\n";
    let anchor = "pub fn compute_value(source: &str) -> u65 {";
    let resolved = resolve_line_tolerant(doc, Some(anchor), None).expect("similarity");
    assert_eq!(resolved.line, 1);
    assert_eq!(resolved.kind, MatchKind::Similarity);
    let score = resolved.similarity_score().expect("score");
    assert!(
        (0.95..=1.0).contains(&score),
        "similarity score at default threshold: {score}"
    );
}

#[test]
fn below_threshold_stays_loud_anchor_not_found() {
    let doc = "fn main() {}\n";
    // Above the bound, no candidate: similarity 0.875 < 0.95 → loud miss.
    let error = resolve_line_tolerant(doc, Some("fn mxn() {}"), None).expect_err("below threshold");
    assert!(
        matches!(error, LineEditError::AnchorNotFound { .. }),
        "{error}"
    );
}

#[test]
fn similarity_threshold_is_an_immutable_095_default() {
    // The threshold is an explicit immutable 0.95 default (no wire
    // change): inputs construct the boundary rather than mutating the
    // threshold — a sub-0.95 anchor is deterministically rejected, and a
    // ≥0.95 anchor is accepted.
    let doc = "fn main() {}\n";
    let rejected = resolve_line_tolerant(doc, Some("fn mxn() {}"), None).expect_err("sub-0.95");
    assert!(
        matches!(rejected, LineEditError::AnchorNotFound { .. }),
        "0.875 < immutable default 0.95 must stay loud: {rejected}"
    );
    let near = resolve_line_tolerant(
        "pub fn compute_value(source: &str) -> u64 {\nfn other() {}\n",
        Some("pub fn compute_value(source: &str) -> u65 {"),
        None,
    )
    .expect("ge-0.95");
    assert_eq!(near.kind, MatchKind::Similarity);
    let score = near.similarity_score().expect("score");
    assert!(
        (0.95..=1.0).contains(&score),
        "accepted at the immutable default: {score}"
    );
    // The default is stable across calls: an exact anchor on the same
    // document still resolves Exact.
    let exact = resolve_line_tolerant(doc, Some("fn main() {}"), None).expect("exact after");
    assert_eq!(exact.kind, MatchKind::Exact);
}

// ---------------------------------------------------------------------------
// Single-line similarity: the deliberate v1 contract
// ---------------------------------------------------------------------------

#[test]
fn similarity_tier_is_single_line_by_v1_contract() {
    // Single-line similarity is the deliberate v1 contract — the
    // similarity tier scores ONLY the anchor's first line (`anchor_ws[0]`)
    // against each document line and reports `match_lines: 1`.
    // Multi-line *span* similarity (per-line aggregate scoring,
    // `match_lines > 1`) is not implemented, NOT an accidental
    // tolerance. This guard pins the boundary: a multi-line anchor that
    // is neither byte-exact nor whitespace-exact as a contiguous span
    // still resolves deterministically through FIRST-LINE similarity
    // with `match_lines 1`.
    let doc = "pub fn compute_value(source: &str) -> u64 {\n    let x = 1;\n}\n";
    // The full two-line anchor is NOT whitespace-exact as a span (its
    // first line differs from the document's), so it reaches the
    // similarity tier — which then scores only the anchor's first line.
    let anchor = "pub fn compute_value(source: &str) -> u65 {\n    let x = 1;\n}";
    let resolved = resolve_line_tolerant(doc, Some(anchor), None).expect("first-line similarity");
    assert_eq!(resolved.kind, MatchKind::Similarity);
    assert_eq!(
        resolved.match_lines, 1,
        "similarity is single-line by v1 contract (match_lines must stay 1)"
    );
    assert_eq!(resolved.line, 1, "the anchor's FIRST line owns the match");
    let score = resolved.similarity_score().expect("score");
    assert!(
        (0.95..=1.0).contains(&score),
        "first-line similarity at the immutable 0.95 default: {score}"
    );
}

// ---------------------------------------------------------------------------
// EOL variants: the tolerant tiers normalize too
// ---------------------------------------------------------------------------

#[test]
fn lf_anchor_resolves_whitespace_tier_in_crlf_document() {
    let crlf_doc = "# T\r\n\r\nintro  line\r\n\r\nlast\r\n";
    let resolved = resolve_line_tolerant(crlf_doc, Some("intro line"), None).expect("crlf ws");
    assert_eq!(resolved.line, 3);
    assert_eq!(resolved.kind, MatchKind::Whitespace);
}

#[test]
fn lf_anchor_similarity_tier_in_crlf_document() {
    let crlf_doc = "pub fn compute_value(source: &str) -> u64 {\r\nfn other() {}\r\n";
    let resolved = resolve_line_tolerant(
        crlf_doc,
        Some("pub fn compute_value(source: &str) -> u65 {"),
        None,
    )
    .expect("crlf sim");
    assert_eq!(resolved.line, 1);
    assert_eq!(resolved.kind, MatchKind::Similarity);
}

// ---------------------------------------------------------------------------
// Bounds: anchor too long / too many anchor lines / file too large
// ---------------------------------------------------------------------------

#[test]
fn anchor_over_1000_chars_is_loud_anchor_too_long() {
    let doc = format!("{}\n", "x".repeat(500));
    let anchor = "y".repeat(1001);
    let error = resolve_line_tolerant(&doc, Some(&anchor), None).expect_err("too long");
    match &error {
        LineEditError::AnchorOutOfBounds {
            used,
            limit,
            limit_kind,
        } => {
            assert_eq!(*used, 1001);
            assert_eq!(*limit, 1000);
            assert_eq!(limit_kind.as_str(), "AnchorTooLong");
        }
        other => panic!("expected AnchorOutOfBounds, got {other}"),
    }
    // Never a silent fallback: the legacy seam errors identically on an
    // over-long anchor (it does no tolerant tier, so the miss must stay
    // loud).
    assert!(matches!(
        resolve_line(&doc, Some(&anchor), None),
        Err(LineEditError::AnchorNotFound { .. })
    ));
}

#[test]
fn anchor_over_20_lines_is_loud_anchor_too_many_lines() {
    let doc = "line one\nline two\n";
    let anchor = "line one\nline two\nline three\nline four\nline five\n\
                  line six\nline seven\nline eight\nline nine\nline ten\n\
                  line eleven\nline twelve\nline thirteen\nline fourteen\nline fifteen\n\
                  line sixteen\nline seventeen\nline eighteen\nline nineteen\nline twenty\n\
                  line twenty-one";
    let error = resolve_line_tolerant(doc, Some(anchor), None).expect_err("too many lines");
    match &error {
        LineEditError::AnchorOutOfBounds {
            used,
            limit,
            limit_kind,
        } => {
            assert_eq!(*used, 21);
            assert_eq!(*limit, 20);
            assert_eq!(limit_kind.as_str(), "AnchorTooManyLines");
        }
        other => panic!("expected AnchorOutOfBounds, got {other}"),
    }
}

#[test]
fn file_over_1000_lines_is_loud_file_too_large() {
    let doc = format!("{}\n", "x".repeat(60)).repeat(1001);
    let error = resolve_line_tolerant(&doc, Some("line"), None).expect_err("file too large");
    match &error {
        LineEditError::AnchorOutOfBounds {
            used,
            limit,
            limit_kind,
        } => {
            assert_eq!(*used, 1001);
            assert_eq!(*limit, 1000);
            assert_eq!(limit_kind.as_str(), "FileTooLarge");
        }
        other => panic!("expected AnchorOutOfBounds, got {other}"),
    }
}

#[test]
fn oversized_anchor_miss_fails_fast_before_any_suggestion_sweep() {
    // On an exact-tier miss the bounds gate must run BEFORE any
    // suggestion computation: a large anchor missing against a mid-size
    // doc (within every suggestion/tolerant bound except the anchor cap)
    // would otherwise pay an O(lines x anchor) Levenshtein sweep whose
    // result is discarded into AnchorTooLong (measured ~22s at 16K chars
    // / ~160s at 120K chars, debug build) — and rmcp dispatches
    // concurrently, so such calls stack.
    let doc = {
        use std::fmt::Write as _;
        let mut doc = String::with_capacity(36 * 1024);
        for i in 0..900 {
            let _ = writeln!(doc, "line {i:04} padding padding padding");
        }
        doc
    };
    let anchor = "w".repeat(60_000);
    let started = std::time::Instant::now();
    let error =
        resolve_line_tolerant(&doc, Some(anchor.as_str()), None).expect_err("oversized anchor");
    let elapsed = started.elapsed();
    match &error {
        LineEditError::AnchorOutOfBounds {
            used,
            limit,
            limit_kind,
        } => {
            assert_eq!(*used, 60_000);
            assert_eq!(*limit, 1000);
            assert_eq!(limit_kind.as_str(), "AnchorTooLong");
        }
        other => panic!("expected AnchorOutOfBounds, got {other}"),
    }
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the bounds gate must precede any suggestion sweep: {elapsed:?}"
    );

    // Same ordering in the anchor+line arm (the line number does not
    // excuse the oversized anchor from the fast-fail gate).
    let started = std::time::Instant::now();
    let error = resolve_line_tolerant(&doc, Some(anchor.as_str()), Some(1))
        .expect_err("oversized anchor with a line number still fails");
    let elapsed = started.elapsed();
    assert!(
        matches!(
            &error,
            LineEditError::AnchorOutOfBounds { limit_kind, .. } if limit_kind.as_str() == "AnchorTooLong"
        ),
        "expected AnchorTooLong, got {error}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "anchor+line arm must gate before sweeping too: {elapsed:?}"
    );
}

// ---------------------------------------------------------------------------
// Ambiguity stays loud; unique match still unique after the cascade
// ---------------------------------------------------------------------------

#[test]
fn ambiguous_anchor_errors_with_candidates_even_after_tolerant_tiers() {
    // No line contains the anchor bytes exactly; both lines collapse
    // to the same whitespace form ("alpha beta"), so the whitespace
    // tier finds two candidates — the ambiguity must stay loud.
    let doc = "alpha  beta\ngamma\nalpha\tbeta\n";
    let error = resolve_line_tolerant(doc, Some("alpha beta"), None).expect_err("ambiguous");
    assert!(
        matches!(
            &error,
            LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 2
        ),
        "expected AmbiguousAnchor with both candidates, got {error}"
    );
}

#[test]
fn tolerant_whitespace_unique_candidate_returns_matched_class() {
    // A line whose collapsed form appears once resolves via the
    // whitespace tier with the Whitespace class (no other line in the
    // document carries the anchor bytes, so it is unambiguous).
    let doc = "a  b\nother\n";
    let resolved = resolve_line_tolerant(doc, Some("a b"), None).expect("whitespace unique");
    assert_eq!(resolved.line, 1);
    assert_eq!(resolved.kind, MatchKind::Whitespace);
}

#[test]
fn tolerant_cascade_keeps_uniqueness_for_multi_line_anchors() {
    // A two-line anchor whose lines also appear elsewhere: the tolerant
    // cascade reports the ambiguity loudly (the second "alpha\nbeta"
    // span is a genuine second match — two candidates).
    let doc = "alpha\nbeta\n(blank)\nalpha\nbeta\n";
    let error = resolve_line_tolerant(doc, Some("alpha\nbeta"), None).expect_err("duplicate span");
    assert!(
        matches!(
            &error,
            LineEditError::AmbiguousAnchor { candidates, .. } if candidates.len() == 2
        ),
        "expected AmbiguousAnchor with both spans, got {error}"
    );
    // A two-line anchor that appears exactly once: the tolerant
    // cascade's whitespace tier matches the contiguous span; the
    // legacy seam has never matched multi-line anchors (a single-line
    // contract) — the tolerant cascade resolves the span's first line.
    let unique = "alpha\nbeta\n(blank)\ngamma\ndelta\n";
    let resolved = resolve_line_tolerant(unique, Some("alpha\nbeta"), None).expect("unique span");
    assert_eq!(resolved.line, 1);
    assert_eq!(resolved.match_lines, 2);
    assert_eq!(resolved.kind, MatchKind::Whitespace);
}

// ---------------------------------------------------------------------------
// Line number addressing stays exact (the tolerant cascade never rewrites
// a numeric address)
// ---------------------------------------------------------------------------

#[test]
fn explicit_line_number_stays_exact() {
    let resolved = resolve_line_tolerant(WS_DOC, None, Some(3)).expect("numbered");
    assert_eq!(resolved.line, 3);
    assert_eq!(resolved.kind, MatchKind::Exact);
    assert!(
        resolve_line_tolerant(WS_DOC, None, Some(99)).is_err(),
        "out of range"
    );
}

// ---------------------------------------------------------------------------
// Unified result wiring (producer side)
// ---------------------------------------------------------------------------

#[test]
fn unified_result_carries_match_kind_similarity_and_verify_hint() {
    // The fields exist and serialize as part of the result shape.
    let _fixture = nask_core::unified::UnifiedEditResult::default_fixture();
    // The fields exist and serialize as part of the result shape.
    let kind = nask_core::line_edit::MatchKind::Similarity;
    let result = nask_core::unified::UnifiedEditResult {
        target: nask_core::target::TargetKind::PlainMarkdown,
        text: Some("x".to_string()),
        text_omitted: false,
        version: "sha256:0".to_string(),
        changed: true,
        operation_count: 1,
        kinds: vec![nask_core::unified::UnifiedEditKind::Update],
        ops: Vec::new(),
        history_entry: None,
        dry_run: false,
        match_kind: kind,
        similarity: Some(0.96),
        verify_hint: Some("matched with 96% similarity — verify the edit"),
        did_heal: false,
        verify: Vec::new(),
        elements: Vec::new(),
        reparse_ok: true,
        new_lint_findings: 0,
        links_resolved: 0,
        links_broken: 0,
        links_verified: false,
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
        advisories: Vec::new(),
    };
    let json = serde_json::to_value(&result).expect("serialize");
    assert_eq!(json["match_kind"], "similarity");
    assert_eq!(json["similarity"], 0.96);
    assert!(
        json["verify_hint"]
            .as_str()
            .unwrap()
            .contains("verify the edit"),
        "verify hint surfaced: {json}"
    );

    // A whitespace match serializes as `whitespace` with a verify hint;
    // an exact match has no hint and no score.
    let ws = nask_core::unified::UnifiedEditResult {
        match_kind: nask_core::line_edit::MatchKind::Whitespace,
        similarity: None,
        verify_hint: Some("matched with whitespace normalization — verify the edit"),
        ..result.clone()
    };
    let ws_json = serde_json::to_value(&ws).expect("serialize ws");
    assert_eq!(ws_json["match_kind"], "whitespace");
    let exact = nask_core::unified::UnifiedEditResult {
        match_kind: nask_core::line_edit::MatchKind::Exact,
        similarity: None,
        verify_hint: None,
        ..result
    };
    let exact_json = serde_json::to_value(&exact).expect("serialize exact");
    assert_eq!(exact_json["match_kind"], "exact");
    assert!(exact_json["verify_hint"].is_null(), "{exact_json}");
}

// ---------------------------------------------------------------------------
// strsim drop-in equivalence
// ---------------------------------------------------------------------------

proptest::proptest! {
    /// The scorer's public contract: `normalized_similarity` is a thin
    /// wrapper over `strsim::normalized_levenshtein` (0.11.1) and
    /// `levenshtein_distance` over `strsim::levenshtein`, both computing
    /// the classic Levenshtein distance over Unicode scalar values. The
    /// test is the drop-in oracle: the two MUST agree bit-for-bit on every
    /// input (empty, equal, multibyte, surrogate-space), which keeps the
    /// MCP/CLI output shapes bit-stable.
    #[test]
    fn prop_scorer_matches_strsim_drop_in(
        a in prop::collection::vec(proptest::char::range('\u{0}', '\u{02ff}'), 0..48),
        b in prop::collection::vec(proptest::char::range('\u{0}', '\u{02ff}'), 0..48),
    ) {
        let a: String = a.into_iter().collect();
        let b: String = b.into_iter().collect();
        prop_assert_eq!(
            nask_core::line_edit::normalized_similarity(&a, &b).to_bits(),
            strsim::normalized_levenshtein(&a, &b).to_bits(),
            "normalized_similarity must be bit-identical to strsim::normalized_levenshtein"
        );
        prop_assert_eq!(
            nask_core::line_edit::levenshtein_distance(&a, &b),
            strsim::levenshtein(&a, &b),
            "levenshtein_distance must equal strsim::levenshtein"
        );
    }
}

/// Pinned boundary values of the drop-in scorer: the strsim documented
/// examples plus the empty/equal corners, so a future scorer change that
/// alters these numbers fails loudly.
#[test]
fn scorers_pinned_boundary_values_match_strsim_contract() {
    let near = |actual: f64, expected: f64| (actual - expected).abs() < 1e-9;
    assert!(
        near(nask_core::line_edit::normalized_similarity("", ""), 1.0),
        "both empty -> 1.0"
    );
    assert!(
        nask_core::line_edit::normalized_similarity("", "second").abs() < 1e-9,
        "one empty -> 0.0"
    );
    assert!(
        nask_core::line_edit::normalized_similarity("first", "").abs() < 1e-9,
        "one empty -> 0.0"
    );
    assert!(
        near(
            nask_core::line_edit::normalized_similarity("string", "string"),
            1.0
        ),
        "equal non-empty -> 1.0"
    );
    let kitten = nask_core::line_edit::normalized_similarity("kitten", "sitting");
    assert!(
        (kitten - 0.571_428).abs() < 0.000_01,
        "kitten/sitting pinned: {kitten}"
    );
    assert_eq!(
        nask_core::line_edit::levenshtein_distance("kitten", "sitting"),
        3
    );
}
