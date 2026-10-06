// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Context-anchored line editing: surgical
//! insert/replace/remove on a single line, addressed by a unique anchor
//! substring or a 1-based line number — or both, when they agree.
//!
//! # The edit model
//!
//! The target line is resolved by **anchor text** (a substring unique to
//! one line — robust to line drift, which is why LLM agents prefer it)
//! or by a **1-based line number** (the exact address). Resolution is
//! strict and loud:
//!
//! - an anchor that matches no line errors (`AnchorNotFound`);
//! - an anchor that matches several lines errors listing the candidates
//!   with their line numbers and content (`AmbiguousAnchor`) — the
//!   agent disambiguates with a more specific anchor or a line number;
//! - a line number out of range errors with the document's line count
//!   (`LineOutOfRange`);
//! - both given together must resolve to the same line
//!   (`AnchorLineMismatch`) — the line number doubles as a
//!   disambiguator for a multi-match anchor.
//!
//! Edits are **byte-preserving outside the target line**: only the
//! target line's bytes change (or the line is inserted/removed at its
//! boundary), so a diff shows exactly the edit. The document's line
//! termination scheme is kept: the final line's missing trailing
//! newline is preserved by replace/remove, and an insert after the
//! final line terminates it first.
//!
//! The ops are pure string surgery; callers own the write path. The
//! canonical doc write path ([`crate::doc::write_doc_text`]) re-parses
//! (parse → mutate → serialize → validate), refreshes the auto fields
//! (`updated`; `content_hash`/`word_count` are gone — git-native
//! integrity) and the config-gated TOC/numbering
//! toggles, and appends a `## History` entry when the write changed the
//! doc.
//!
//! # Blank-line separation guard
//!
//! A line edit must never strip a fenced block, list, or table of the
//! blank line that separates it from adjacent content (the MD031/MD032/
//! MD058 invariants of the new default lint set): the ops reject an
//! edit that would remove or bypass a **separator blank** with
//! [`LineEditError::BlankSeparationGuard`], naming the line and the
//! rule. Concretely:
//!
//! - removing a separator blank (or replacing it with content) is
//!   rejected;
//! - inserting a non-blank line directly before an opening fence, the
//!   first item of a list, or a table header row is rejected;
//! - inserting directly after a closing fence or the last table row is
//!   rejected;
//! - inserting adjacent to a separator blank is rejected only when the
//!   inserted line would land between the blank and the block on the
//!   other side (the prose side merges harmlessly, and the list side of
//!   a list-end separator absorbs the line as a lazy continuation);
//! - edits **inside** blocks stay legal (after an opening fence,
//!   before a closing fence, between list items, between table rows), a
//!   blank-line insert is always legal, and structure edits on the
//!   block's own lines (replacing a fence line, an item marker, or a
//!   table row) are free-form as before — the guard protects the
//!   blank-line invariant, not the block structure.
//!
//! # Tolerant matching tier
//!
//! Beyond exact resolution, [`resolve_line_tolerant`] runs the
//! deterministic cascade: **exact-first**, then
//! **whitespace-normalized** (per-line trim), then **bounded
//! Levenshtein similarity** with a default threshold of 0.95 (VS Code's
//! `replace_string_in_file` cascade). Every approximate result carries
//! its `MatchKind` class and a similarity score; results classified
//! `Whitespace`/`Similarity` must be verified by the caller (the
//! "verify the edit" confidence flag). Inputs beyond the bounds
//! (anchor > 1,000 chars, anchor > 20 lines, document > 1,000 lines)
//! error loudly with `AnchorOutOfBounds` — never a silent fallback —
//! and ambiguity stays loud with its candidates.
//!
//! # Scorer provenance
//!
//! The similarity scorer is `strsim::normalized_levenshtein` (strsim
//! 0.11.1, MIT, zero-dependency, maintained by the `RapidFuzz` org) —
//! classic Levenshtein distance over Unicode scalar values via a
//! two-row DP, normalized `1 - distance/max_len`. It replaced the prior
//! hand-rolled bounded row-DP (`normalized_similarity` /
//! `levenshtein_distance`) as a drop-in: the same algorithm, the same
//! normalization, bit-identical outputs (proven by a property test
//! against the crate in `line_edit_tolerant_test`), so wire goldens do
//! not shift. The ≤1,000-char anchor bound that keeps comparisons
//! bounded remains a caller-side contract enforced by
//! `check_tolerant_bounds` against `limits::ANCHOR_MAX_CHARS`.
//! # Edit-failure suggestions
//!
//! A failed anchor resolution is not a dead end: [`LineEditError::
//! AnchorNotFound`] carries the top closest-line candidates (bounded
//! 1–2 rows of [`LineCandidate`] — line number, content, similarity
//! score) computed deterministically under a size guard that bounds all
//! three axes (anchor ≤1,000 chars, ≤1000 lines, ≤100KB), and
//! [`LineEditError::AmbiguousAnchor`] keeps its numbered exact
//! candidates with an explicit disambiguation action. Both failures
//! render a human-readable recovery line (`… pass --line N`) and build
//! the structured SAFEdit-FAL feedback block via
//! [`LineEditError::edit_failure_suggestion`] (failed operation +
//! expected region + numbered candidate lines + next action). The
//! suggestions are advisory only — they are NEVER applied as a fuzzy
//! match; the exact-match success path is untouched. On the tolerant
//! path the candidates are computed once, at the failure boundary
//! behind the bounds gate — an oversized-anchor miss fails fast with
//! [`LineEditError::AnchorOutOfBounds`] and never pays a scoring sweep.
//! The ambiguity path's scoring is bounded too:
//! ambiguity errors exist before any bounds gate, so
//! `scored_candidates` gates itself on the same axes (anchor chars,
//! candidate count, candidate bytes) and emits the skip note instead of
//! computing when any is exceeded.
use serde::Serialize;

/// How a tolerant match resolved its target: the match
/// class every tolerant result carries, so the caller can surface the
/// confidence contract to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    /// The anchor matched a line byte-exactly (or the target was
    /// addressed by line number). No confidence flag needed.
    #[default]
    Exact,
    /// The anchor matched only after per-line whitespace normalization
    /// (leading/trailing/interior runs collapsed). Approximate — the
    /// caller should verify the edit.
    Whitespace,
    /// The anchor matched a line through bounded Levenshtein similarity
    /// at or above the threshold. Approximate, with a float score — the
    /// caller MUST verify the edit.
    Similarity,
    /// RESERVED for a future healing path: the anchor
    /// failed every tolerant tier and a healing pass recovered it. The
    /// cascade never produces this arm — it exists so the
    /// wire taxonomy is stable (`healed`) before the capability-gated
    /// path lands.
    Healed,
}

impl MatchKind {
    /// The stable classification string: `exact | whitespace |
    /// similarity` (the issue's `exact|whitespace|fuzzy|similarity`
    /// classification; `Similarity` is the fuzzy tier — VS Code's
    /// cascade splits the same fallback into line-fuzzy and similarity).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Whitespace => "whitespace",
            Self::Similarity => "similarity",
            Self::Healed => "healed",
        }
    }

    /// Whether this match class is approximate: whitespace and
    /// similarity results must be verified by the caller. The reserved
    /// `healed` arm verifies too (healing rewrites what the caller
    /// asked for — a future healing contract will refine this).
    #[must_use]
    pub const fn is_approximate(self) -> bool {
        !matches!(self, Self::Exact)
    }

    /// The threshold used for the similarity tier.
    #[must_use]
    pub const fn similarity_threshold() -> f64 {
        0.95
    }
}

impl std::fmt::Display for MatchKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What bound a tolerant input exceeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    /// The anchor is longer than `limit` (1,000) chars.
    AnchorTooLong,
    /// The anchor spans more than `limit` (20) lines.
    AnchorTooManyLines,
    /// The document has more than `limit` (1,000) lines.
    FileTooLarge,
}

impl std::fmt::Display for LimitKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl LimitKind {
    /// The stable classification string: `AnchorTooLong` |
    /// `AnchorTooManyLines` | `FileTooLarge`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnchorTooLong => "AnchorTooLong",
            Self::AnchorTooManyLines => "AnchorTooManyLines",
            Self::FileTooLarge => "FileTooLarge",
        }
    }
}

/// One candidate line of an ambiguous anchor match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguityCandidate {
    /// 1-based line number.
    pub line: usize,
    /// The line's content (without its terminator).
    pub content: String,
}

/// One closest-line candidate suggested after a failed anchor
/// resolution: the 1-based line number, its content, and
/// its similarity score against the anchor. Advisory only — a
/// suggestion is never applied.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct LineCandidate {
    /// The 1-based line number of the suggested line.
    pub line: usize,
    /// The suggested line's content (without its terminator).
    pub content: String,
    /// The normalized Levenshtein similarity between the anchor and the
    /// line (whitespace-collapsed on both sides), in `[0, 1]`, rounded
    /// to 4 decimal places.
    pub score: f64,
}

/// Size guard for closest-line suggestion computation:
/// suggestions are computed only when the anchor and the document are
/// within ALL bounds; beyond any axis the caller gets the plain error
/// with the explicit skip note ([`SUGGESTIONS_SKIPPED_NOTE`]) instead
/// of unbounded work.
pub mod suggestion_limits {
    /// Maximum document lines for suggestion computation (mirrors
    /// [`crate::line_edit::limits::FILE_MAX_LINES`]).
    pub const FILE_MAX_LINES: usize = super::limits::FILE_MAX_LINES;
    /// Maximum document size in bytes for suggestion computation.
    pub const FILE_MAX_BYTES: usize = 100 * 1024;
    /// Maximum TOTAL candidate-content bytes the ambiguity scorer will
    /// score: mirrors [`FILE_MAX_BYTES`] — the matched
    /// lines' combined payload gets the same envelope the not-found
    /// sweep gives the whole document, so both suggestion paths share
    /// one worst case (≤1,000-char key × ≤100KiB ⇒ ≤10^8 DP cells,
    /// identical to `closest_line_candidates`' accepted bound).
    pub const CANDIDATES_MAX_TOTAL_BYTES: usize = FILE_MAX_BYTES;
    /// How many closest lines are suggested at most (top-1/2).
    pub const TOP_N: usize = 2;
}

/// The recovery hint on an anchor-not-found failure:
/// re-read first, then address by line number — never a silent fuzzy
/// apply.
pub const NOT_FOUND_NEXT_ACTION: &str =
    "re-read the doc (the anchor may have drifted) or pass --line N";

/// The recovery hint on an ambiguous-anchor failure: pick a
/// listed candidate by line number or make the anchor more specific.
pub const AMBIGUOUS_NEXT_ACTION: &str = "re-read the doc and disambiguate: pass --line N with one of the candidates above, \
     or use a more specific anchor";

/// Why suggestions are absent when the size guard tripped.
pub const SUGGESTIONS_SKIPPED_NOTE: &str = "target too large for suggestions";

/// Where the inserted lines land relative to the target line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InsertPosition {
    /// After the target line (default).
    #[default]
    After,
    /// Before the target line.
    Before,
}

/// Errors from resolving an edit target and from the edit ops.
///
/// The anchor-resolution failures (`AnchorNotFound`, `AmbiguousAnchor`)
/// carry recovery suggestions; `PartialEq` only — the
/// suggestion scores are floats.
#[derive(Debug, Clone, PartialEq)]
pub enum LineEditError {
    /// Neither an anchor nor a line number was given.
    MissingTarget,
    /// The anchor matches no line. Carries the top closest-line
    /// candidates by similarity (bounded 1–2, deterministic order)
    /// computed within the size guard — or the explicit skip note when
    /// the guard tripped. The suggestions are advisory:
    /// nothing is applied.
    AnchorNotFound {
        /// The anchor substring.
        anchor: String,
        /// Closest-line candidates, best first; empty when the guard
        /// tripped or no line shares any character with the anchor.
        suggestions: Vec<LineCandidate>,
        /// Present ([`SUGGESTIONS_SKIPPED_NOTE`]) when candidate
        /// computation was skipped because the document exceeded the
        /// size guard.
        note: Option<&'static str>,
    },
    /// The anchor matches several lines; the exact candidates are
    /// listed with their line numbers and content, and the error names
    /// the disambiguation action ([`AMBIGUOUS_NEXT_ACTION`]).
    AmbiguousAnchor {
        /// The anchor substring.
        anchor: String,
        /// Every matching line with its content, in document order.
        candidates: Vec<AmbiguityCandidate>,
        /// The structured next action: how to recover.
        hint: &'static str,
    },
    /// The line number is outside the document's 1-based range.
    LineOutOfRange {
        /// The requested 1-based line number.
        line: usize,
        /// The document's line count.
        total: usize,
    },
    /// Anchor and line number disagree on the target.
    AnchorLineMismatch {
        /// The anchor substring.
        anchor: String,
        /// The given line number.
        line: usize,
        /// The line the anchor actually resolves to.
        anchor_line: usize,
    },
    /// The edit targets the blank-line separator of a fenced block,
    /// list, or table: applying it would merge the block
    /// into adjacent content (MD031/MD032/MD058). Pick a different
    /// target line.
    BlankSeparationGuard {
        /// The 1-based line the edit addressed.
        line: usize,
        /// What the blank line or boundary line separates (e.g. "the
        /// closing fence of a fenced code block").
        detail: String,
    },
    /// A tolerant-match input exceeded its bounds: the
    /// anchor is longer than 1,000 chars, spans more than 20 lines, or
    /// the document has more than 1,000 lines. Loud, never a silent
    /// fallback — the caller must shrink the anchor or edit in smaller
    /// pieces.
    AnchorOutOfBounds {
        /// The measured value (anchor char count, anchor line count, or
        /// document line count).
        used: usize,
        /// The bound that was exceeded (1000/20/1000).
        limit: usize,
        /// Which bound: `AnchorTooLong` | `AnchorTooManyLines` |
        /// `FileTooLarge`.
        limit_kind: LimitKind,
    },
}

impl std::fmt::Display for LineEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingTarget => f.write_str(
                "no edit target: give a unique `anchor` substring or a 1-based `line` number",
            ),
            Self::AnchorNotFound {
                anchor,
                suggestions,
                note,
            } => {
                write!(f, "anchor {anchor:?} matches no line in the document")?;
                if !suggestions.is_empty() {
                    write!(f, " — closest line(s): ")?;
                    for (index, candidate) in suggestions.iter().enumerate() {
                        if index > 0 {
                            write!(f, ", ")?;
                        }
                        write!(
                            f,
                            "line {}: {:?} (similarity {})",
                            candidate.line, candidate.content, candidate.score
                        )?;
                    }
                    write!(f, "; {NOT_FOUND_NEXT_ACTION}")?;
                } else if let Some(note) = note {
                    write!(f, " — {note}")?;
                }
                Ok(())
            }
            Self::AmbiguousAnchor {
                anchor,
                candidates,
                hint,
            } => {
                write!(
                    f,
                    "anchor {anchor:?} is ambiguous: matches {} line(s)",
                    candidates.len()
                )?;
                for candidate in candidates {
                    write!(f, " — line {}: {:?}", candidate.line, candidate.content)?;
                }
                write!(f, "; {hint}")
            }
            Self::LineOutOfRange { line, total } => {
                write!(
                    f,
                    "line {line} is out of range (document has {total} line(s))"
                )
            }
            Self::AnchorLineMismatch {
                anchor,
                line,
                anchor_line,
            } => write!(
                f,
                "anchor {anchor:?} resolves to line {anchor_line}, not line {line}"
            ),
            Self::BlankSeparationGuard { line, detail } => write!(
                f,
                "line {line} is {detail}: the edit would merge the block into adjacent \
                 content (MD031/MD032/MD058); target a different line"
            ),
            Self::AnchorOutOfBounds {
                used,
                limit,
                limit_kind,
            } => write!(
                f,
                "tolerant match input out of bounds: {limit_kind} — {used} exceeds the \
                 limit of {limit}. Narrow the anchor (≤1000 chars, ≤20 lines) or edit \
                 the document (≤1000 lines) in smaller pieces; no fuzzy fallback was applied"
            ),
        }
    }
}

impl std::error::Error for LineEditError {}

/// The structured edit-failure feedback block (the `SAFEdit`
/// structure): the failed operation, the expected
/// region, numbered candidate lines, and the next action. Suggestions
/// are advisory — they are never applied (the fuzzy gate stays with the
/// verified cascade).
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct EditFailureSuggestion {
    /// The failed operation kind: `insert | replace | remove`.
    pub operation: &'static str,
    /// What the selector was expected to address (echoes the anchor).
    pub expected_region: String,
    /// Numbered candidate lines. Similarity-ranked (scores attached)
    /// for an anchor miss; document order with their similarity scores
    /// for an ambiguity — in both cases only within the size guard;
    /// beyond it the list is empty and [`Self::note`]
    /// carries the skip reason.
    pub candidates: Vec<LineCandidate>,
    /// The next action ("re-read the doc … or pass --line N").
    pub next_action: &'static str,
    /// Present ([`SUGGESTIONS_SKIPPED_NOTE`]) when candidate
    /// computation was skipped because the target exceeded the size
    /// guard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// One rendered candidate row shared by the compact list and the
/// human block ("line 2: \"first\" (similarity 0.8)").
fn candidate_row(candidate: &LineCandidate) -> String {
    format!(
        "line {}: {:?} (similarity {})",
        candidate.line, candidate.content, candidate.score
    )
}

impl EditFailureSuggestion {
    /// The compact single-line candidate list ("line 2: \"first\"
    /// (similarity 0.8), …") embedded into verdict suggestions and
    /// error text.
    #[must_use]
    pub fn render_candidates(&self) -> String {
        self.candidates
            .iter()
            .map(candidate_row)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl LineEditError {
    /// Whether this failure is an anchor-resolution miss that carries
    /// recovery suggestions.
    #[must_use]
    pub const fn is_anchor_failure(&self) -> bool {
        matches!(
            self,
            Self::AnchorNotFound { .. } | Self::AmbiguousAnchor { .. }
        )
    }

    /// The structured recovery suggestion for this failure
    /// — [`Some`] with the SAFEdit-FAL block for
    /// `AnchorNotFound` / `AmbiguousAnchor`, [`None`] for every other
    /// failure.
    ///
    /// The candidates of an ambiguous anchor carry their real
    /// similarity scores against the anchor (document order); the
    /// candidates of a missed anchor are its bounded top-2 by
    /// similarity, best first. Both computations run under the size
    /// guard: a target beyond it yields empty candidates plus the skip
    /// note instead of unbounded scoring (one for the miss, one for
    /// the ambiguity).
    #[must_use]
    pub fn edit_failure_suggestion(
        &self,
        operation: &'static str,
    ) -> Option<EditFailureSuggestion> {
        match self {
            Self::AnchorNotFound {
                anchor,
                suggestions,
                note,
            } => Some(EditFailureSuggestion {
                operation,
                expected_region: format!("one line containing the anchor {anchor:?}"),
                candidates: suggestions.clone(),
                next_action: NOT_FOUND_NEXT_ACTION,
                note: *note,
            }),
            Self::AmbiguousAnchor {
                anchor,
                candidates,
                hint,
            } => {
                let (scored, note) = scored_candidates(anchor, candidates);
                Some(EditFailureSuggestion {
                    operation,
                    expected_region: format!("exactly one line containing the anchor {anchor:?}"),
                    candidates: scored,
                    next_action: hint,
                    note,
                })
            }
            _ => None,
        }
    }
}

/// The whitespace-collapse key used by the similarity tier and the
/// suggestion scorer (per-line trim + interior runs collapsed).
fn collapse_key(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Score every ambiguity candidate's content against the anchor with
/// the same normalized Levenshtein metric the similarity tier uses
/// (deterministic; document order preserved).
///
/// Bounded work: scoring runs only when the anchor is
/// within [`limits::ANCHOR_MAX_CHARS`] AND the matched candidates stay
/// within the [`suggestion_limits`] envelopes (count ≤1000 lines —
/// candidates are document lines; combined content ≤
/// [`suggestion_limits::CANDIDATES_MAX_TOTAL_BYTES`]). Ambiguity errors
/// are constructed before any bounds gate, so the guard lives here,
/// where the scoring happens. Beyond any axis nothing is scored and the
/// skip note ([`SUGGESTIONS_SKIPPED_NOTE`]) is returned instead — the
/// same contract as [`closest_line_candidates`] — never partial
/// scoring.
fn scored_candidates(
    anchor: &str,
    matched: &[AmbiguityCandidate],
) -> (Vec<LineCandidate>, Option<&'static str>) {
    let anchor_chars = anchor.chars().count();
    // Checked sum: an overflow can only mean the payload is absurdly
    // over budget anyway — treat it as tripped, never panic.
    let total_bytes = matched.iter().try_fold(0usize, |acc, candidate| {
        acc.checked_add(candidate.content.len())
    });
    let Some(total_bytes) = total_bytes else {
        return (Vec::new(), Some(SUGGESTIONS_SKIPPED_NOTE));
    };
    if anchor_chars > limits::ANCHOR_MAX_CHARS
        || matched.len() > suggestion_limits::FILE_MAX_LINES
        || total_bytes > suggestion_limits::CANDIDATES_MAX_TOTAL_BYTES
    {
        return (Vec::new(), Some(SUGGESTIONS_SKIPPED_NOTE));
    }
    let anchor_key = collapse_key(&anchor.replace("\r\n", "\n"));
    let candidates = matched
        .iter()
        .map(|candidate| LineCandidate {
            line: candidate.line,
            content: candidate.content.clone(),
            score: round_similarity(normalized_similarity(
                &anchor_key,
                &collapse_key(&candidate.content),
            )),
        })
        .collect();
    (candidates, None)
}

/// Compute the top closest-line candidates for a missed anchor
/// — up to [`suggestion_limits::TOP_N`] lines ranked by
/// normalized Levenshtein similarity against the whitespace-collapsed
/// anchor — higher score first, ties broken by ascending line number;
/// zero-similarity lines are never suggested.
///
/// Bounded work: the scan runs only within the size guard (anchor
/// ≤1,000 chars per [`limits::ANCHOR_MAX_CHARS`], ≤1000 lines AND
/// ≤100KB); beyond any axis the returned list is empty and the skip
/// note is set instead of doing unbounded scoring work. Allocations
/// stay bounded too — per-line contents are materialized only for the
/// selected top-N rows.
fn closest_line_candidates(text: &str, anchor: &str) -> (Vec<LineCandidate>, Option<&'static str>) {
    if anchor.chars().count() > limits::ANCHOR_MAX_CHARS
        || line_count(text) > suggestion_limits::FILE_MAX_LINES
        || text.len() > suggestion_limits::FILE_MAX_BYTES
    {
        return (Vec::new(), Some(SUGGESTIONS_SKIPPED_NOTE));
    }
    let ranges = byte_ranges(text);
    let anchor_key = collapse_key(&anchor.replace("\r\n", "\n"));
    let mut scored: Vec<(f64, usize)> = ranges
        .iter()
        .enumerate()
        .map(|(index, (start, end))| {
            let collapsed = collapse_key(line_content(text, *start, *end));
            (normalized_similarity(&anchor_key, &collapsed), index + 1)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();
    // Deterministic order: best score first, ascending line number on
    // ties (`total_cmp` keeps NaN-free floats totally ordered).
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let candidates = scored
        .into_iter()
        .take(suggestion_limits::TOP_N)
        .map(|(score, line)| {
            let (start, end) = ranges[line - 1];
            LineCandidate {
                line,
                content: line_content(text, start, end).to_string(),
                score: round_similarity(score),
            }
        })
        .collect();
    (candidates, None)
}

/// Build an [`LineEditError::AnchorNotFound`] with its computed
/// suggestions: every construction site has the document
/// text at hand.
fn anchor_not_found_error(text: &str, anchor: &str) -> LineEditError {
    let (suggestions, note) = closest_line_candidates(text, anchor);
    LineEditError::AnchorNotFound {
        anchor: anchor.to_string(),
        suggestions,
        note,
    }
}

/// Resolve the 1-based target line of an edit: a unique `anchor`
/// substring of exactly one line, or the exact `line` number, or both —
/// where the line number doubles as a disambiguator for a multi-match
/// anchor (a unique anchor must still agree exactly with the line).
///
/// # Errors
///
/// [`LineEditError::MissingTarget`] when neither is given;
/// [`LineEditError::AnchorNotFound`] when the anchor matches no line;
/// [`LineEditError::AmbiguousAnchor`] when it matches several lines and
/// the given line (if any) is not one of the candidates (candidates
/// listed); [`LineEditError::LineOutOfRange`] when the line number is
/// outside `1..=line_count`; [`LineEditError::AnchorLineMismatch`] when
/// both are given and a unique anchor disagrees with the line.
pub fn resolve_line(
    text: &str,
    anchor: Option<&str>,
    line: Option<usize>,
) -> Result<usize, LineEditError> {
    let (anchor, line) = (anchor, line);
    match (anchor, line) {
        (None, None) => Err(LineEditError::MissingTarget),
        (Some(anchor), None) => anchor_line(text, anchor),
        (None, Some(line)) => number_line(text, line),
        (Some(anchor), Some(line)) => {
            // The line number doubles as a disambiguator for a
            // multi-match anchor: a unique match must agree exactly
            // (AnchorLineMismatch), while an ambiguous match resolves to
            // the given line when it is one of the candidates.
            let matches = anchor_matches(text, anchor);
            match matches.len() {
                0 => Err(anchor_not_found_error(text, anchor)),
                1 => {
                    let anchor_line = matches[0].line;
                    if anchor_line == line {
                        Ok(line)
                    } else {
                        Err(LineEditError::AnchorLineMismatch {
                            anchor: anchor.to_string(),
                            line,
                            anchor_line,
                        })
                    }
                }
                _ => {
                    if matches.iter().any(|candidate| candidate.line == line) {
                        Ok(line)
                    } else {
                        Err(LineEditError::AmbiguousAnchor {
                            anchor: anchor.to_string(),
                            candidates: matches,
                            hint: AMBIGUOUS_NEXT_ACTION,
                        })
                    }
                }
            }
        }
    }
}

/// The tolerant-match bounds (mirroring VS Code's
/// `replace_string_in_file` caps).
pub mod limits {
    /// Maximum anchor length in characters.
    pub const ANCHOR_MAX_CHARS: usize = 1000;
    /// Maximum number of lines an anchor may span.
    pub const ANCHOR_MAX_LINES: usize = 20;
    /// Maximum number of lines in the edited document.
    pub const FILE_MAX_LINES: usize = 1000;
}

/// The result of a tolerant line resolution: the resolved
/// 1-based line plus its [`MatchKind`] class and the similarity score
/// when the similarity tier produced the match.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedLine {
    /// 1-based resolved target line.
    pub line: usize,
    /// How many document lines the anchor spanned (`1` for a
    /// single-line anchor).
    pub match_lines: usize,
    /// The match class: exact / whitespace-normalized / similarity.
    pub kind: MatchKind,
    /// The similarity score in `[0, 1]` when [`Self::kind`] is
    /// [`MatchKind::Similarity`]; `None` otherwise.
    similarity_score: Option<f64>,
}

impl ResolvedLine {
    /// Whether this tolerant result is approximate and must be verified
    /// by the caller (whitespace or similarity).
    #[must_use]
    pub const fn needs_verification(self) -> bool {
        self.kind.is_approximate()
    }

    /// Whether this tolerant result is a whitespace-normalized or
    /// similarity match that must be verified.
    #[must_use]
    pub const fn similarity(self) -> bool {
        self.kind.is_approximate()
    }

    /// The similarity score when the similarity tier produced the match.
    #[must_use]
    pub const fn similarity_score(self) -> Option<f64> {
        self.similarity_score
    }
}

/// The similarity tier's threshold: an explicit, immutable 0.95 default
/// (not runtime-settable; no new parameters, no wire/schema drift). The
/// value stays tied to the public
/// [`MatchKind::similarity_threshold`] so the two cannot diverge.
const SIMILARITY_THRESHOLD: f64 = MatchKind::similarity_threshold();

const fn similarity_threshold() -> f64 {
    SIMILARITY_THRESHOLD
}

/// Resolve the 1-based target line with the deterministic tolerant
/// cascade: **exact-first**, then **whitespace-normalized**
/// (per-line trim), then **bounded Levenshtein similarity** at or above
/// the threshold (a fixed immutable 0.95). Returns the
/// [`ResolvedLine`] with its match class; a line-number-only address
/// resolves exactly (the tolerant tiers never rewrite a numeric
/// address).
///
/// The bounds are fixed: the anchor may not exceed 1,000 chars or 20
/// lines, and the document may not exceed 1,000 lines. An over-limit
/// input errors loudly with [`LineEditError::AnchorOutOfBounds`]
/// (naming the used/limit and the `AnchorTooLong` |
/// `AnchorTooManyLines` | `FileTooLarge` kind) — never a silent
/// fallback. Ambiguity stays loud with the candidates.
///
/// When called with only `anchor` (and no `line`), the tolerant tiers
/// are the resolution; [`resolve_line`] keeps the strict exact-only
/// contract (the legacy `doc line` seam is unchanged).
///
/// # Errors
///
/// The same errors as [`resolve_line`], plus
/// [`LineEditError::AnchorOutOfBounds`] when a tolerant input exceeds
/// its bounds.
pub fn resolve_line_tolerant(
    text: &str,
    anchor: Option<&str>,
    line: Option<usize>,
) -> Result<ResolvedLine, LineEditError> {
    match (anchor, line) {
        (None, None) => Err(LineEditError::MissingTarget),
        (Some(anchor), None) => {
            // The exact tier is the legacy seam; it is deliberately kept
            // byte-strict (a plain exact miss stays an exact `AnchorNotFound`).
            // The miss is detected WITHOUT constructing the enriched error
            // suggestion computation is deferred past the
            // bounds gate to the tolerant failure boundary, so an
            // oversized-anchor miss fails fast instead of paying a
            // discarded scoring sweep.
            let matches = anchor_matches(text, anchor);
            match matches.len() {
                0 => {
                    check_tolerant_bounds(text, anchor)?;
                    tolerant_anchor_line(text, anchor)
                }
                1 => Ok(ResolvedLine {
                    line: matches[0].line,
                    match_lines: 1,
                    kind: MatchKind::Exact,
                    similarity_score: None,
                }),
                _ => Err(LineEditError::AmbiguousAnchor {
                    anchor: anchor.to_string(),
                    candidates: matches,
                    hint: AMBIGUOUS_NEXT_ACTION,
                }),
            }
        }
        (None, Some(line)) => Ok(ResolvedLine {
            line: number_line(text, line)?,
            match_lines: 1,
            kind: MatchKind::Exact,
            similarity_score: None,
        }),
        (Some(anchor), Some(line)) => {
            // The line number doubles as a disambiguator (the exact
            // contract first, with the tolerant tiers behind it). As in
            // the anchor-only arm, the exact tier never constructs its
            // error here — every miss flows through the bounds gate and
            // the tolerant cascade, which own suggestion computation at
            // their failure boundary.
            let matches = anchor_matches(text, anchor);
            match matches.len() {
                0 => {
                    check_tolerant_bounds(text, anchor)?;
                    match tolerant_anchor_line(text, anchor) {
                        Ok(resolved) => {
                            if resolved.line == line {
                                Ok(resolved)
                            } else {
                                Err(LineEditError::AnchorLineMismatch {
                                    anchor: anchor.to_string(),
                                    line,
                                    anchor_line: resolved.line,
                                })
                            }
                        }
                        Err(ambiguous @ LineEditError::AmbiguousAnchor { .. }) => {
                            // The given line disambiguates the tolerant
                            // candidates exactly like the exact tier.
                            if matches!(
                                &ambiguous,
                                LineEditError::AmbiguousAnchor { candidates, .. }
                                    if candidates.iter().any(|c| c.line == line)
                            ) {
                                Ok(ResolvedLine {
                                    line,
                                    match_lines: 1,
                                    kind: MatchKind::Similarity,
                                    similarity_score: None,
                                })
                            } else {
                                Err(ambiguous)
                            }
                        }
                        Err(other) => Err(other),
                    }
                }
                1 => {
                    let resolved = matches[0].line;
                    if resolved == line {
                        Ok(ResolvedLine {
                            line,
                            match_lines: 1,
                            kind: MatchKind::Exact,
                            similarity_score: None,
                        })
                    } else {
                        Err(LineEditError::AnchorLineMismatch {
                            anchor: anchor.to_string(),
                            line,
                            anchor_line: resolved,
                        })
                    }
                }
                _ => {
                    if matches.iter().any(|candidate| candidate.line == line) {
                        Ok(ResolvedLine {
                            line,
                            match_lines: 1,
                            kind: MatchKind::Exact,
                            similarity_score: None,
                        })
                    } else {
                        Err(LineEditError::AmbiguousAnchor {
                            anchor: anchor.to_string(),
                            candidates: matches,
                            hint: AMBIGUOUS_NEXT_ACTION,
                        })
                    }
                }
            }
        }
    }
}

/// The tolerant fallback: whitespace-normalized, then bounded
/// Levenshtein similarity. Only called when the exact tier found no
/// match (bounds already checked).
fn tolerant_anchor_line(text: &str, anchor: &str) -> Result<ResolvedLine, LineEditError> {
    let lines = byte_ranges(text);
    let anchor_lf = normalize_newlines(anchor, "\n");
    let anchor_lines: Vec<&str> = anchor_lf
        .strip_suffix('\n')
        .unwrap_or(&anchor_lf)
        .split('\n')
        .collect();

    // Tier 1: whitespace-normalized (per-line trim). Collapse runs and
    // trim both ends of the anchor lines and the document lines.
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let anchor_ws: Vec<String> = anchor_lines.iter().map(|l| collapse(l)).collect();
    let mut ws_matches: Vec<AmbiguityCandidate> = Vec::new();
    for (index, (start, end)) in lines.iter().enumerate() {
        let content = line_content(text, *start, *end);
        let collapsed = collapse(content);
        if collapsed == anchor_ws[0] {
            let mut span_len = 1;
            // A multi-line anchor matches a contiguous span of lines:
            // every line of the anchor must collapse to the
            // corresponding document line, and the span is
            // unambiguous only when no OTHER span starts there.
            if anchor_lines.len() > 1 {
                let all_lines_match = lines
                    .iter()
                    .skip(index)
                    .take(anchor_lines.len())
                    .enumerate()
                    .all(|(offset, (s, e))| {
                        collapse(line_content(text, *s, *e)) == anchor_ws[offset]
                    });
                if !all_lines_match {
                    continue;
                }
                span_len = anchor_lines.len();
            }
            ws_matches.push(AmbiguityCandidate {
                line: index + 1,
                content: if span_len > 1 {
                    lines
                        .iter()
                        .skip(index)
                        .take(span_len)
                        .map(|(s, e)| line_content(text, *s, *e))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    content.to_string()
                },
            });
        }
    }
    match ws_matches.len() {
        1 => {
            // A whitespace candidate is unique only when the document
            // has no OTHER line whose content contains the anchor
            // (a second line that carries the anchor bytes keeps the
            // ambiguity loud, matching the exact-seam contract).
            if lines.iter().enumerate().all(|(other_index, (start, end))| {
                let other = line_content(text, *start, *end);
                other_index == ws_matches[0].line - 1 || !other.contains(anchor)
            }) {
                return Ok(ResolvedLine {
                    line: ws_matches[0].line,
                    match_lines: anchor_lines.len().max(1),
                    kind: MatchKind::Whitespace,
                    similarity_score: None,
                });
            }
            return Err(LineEditError::AmbiguousAnchor {
                anchor: anchor.to_string(),
                candidates: ws_matches,
                hint: AMBIGUOUS_NEXT_ACTION,
            });
        }
        n if n > 1 => {
            return Err(LineEditError::AmbiguousAnchor {
                anchor: anchor.to_string(),
                candidates: ws_matches,
                hint: AMBIGUOUS_NEXT_ACTION,
            });
        }
        _ => {}
    }

    // Tier 2: bounded Levenshtein similarity. Each document line is
    // a candidate; the best score at or above the threshold wins, ties
    // stay loud.
    let threshold = similarity_threshold();
    let mut best: Option<(usize, f64)> = None;
    for (index, (start, end)) in lines.iter().enumerate() {
        let content = line_content(text, *start, *end);
        let score = normalized_similarity(&anchor_ws[0], &collapse(content));
        if score >= threshold && best.is_none_or(|(_, s)| score > s) {
            best = Some((index + 1, score));
        }
    }
    match best {
        Some((line, score)) => Ok(ResolvedLine {
            line,
            match_lines: 1,
            kind: MatchKind::Similarity,
            similarity_score: Some(round_similarity(score)),
        }),
        // Bounds were checked before the tolerant tiers ran, so the
        // suggestion computation stays within the size guard here.
        None => Err(anchor_not_found_error(text, anchor)),
    }
}

/// The content of one line range, excluding its full terminator
/// (CRLF-aware).
fn line_content(text: &str, start: usize, end: usize) -> &str {
    let terminated = end < text.len() || text.ends_with('\n');
    let content_end = if terminated {
        terminated_content_end(text, end)
    } else {
        end
    };
    &text[start..content_end]
}

/// Normalized Levenshtein similarity in `[0, 1]`: 1 minus the edit
/// distance over the longer length (`1 - distance / max_len`), the
/// shape VS Code's `calculateSimilarity` uses.
///
/// Drop-in delegation to `strsim::normalized_levenshtein`
/// (0.11.1, MIT, zero-dep, `RapidFuzz` org) — the maintained version of
/// the same classic two-row DP over Unicode scalar values the previous
/// hand-rolled scorer implemented, normalized identically, so every
/// output is bit-identical (proven by the drop-in property test in
/// `line_edit_tolerant_test`). The tolerant tier's ≤1,000-char anchor
/// bound stays enforced by the caller (`check_tolerant_bounds`).
#[must_use]
pub fn normalized_similarity(a: &str, b: &str) -> f64 {
    strsim::normalized_levenshtein(a, b)
}

/// Round a similarity to 4 decimal places (stable output for the score
/// surfaced in results).
fn round_similarity(score: f64) -> f64 {
    (score * 10_000.0).round() / 10_000.0
}

/// The Levenshtein edit distance between `a` and `b` (delegates to
/// `strsim::levenshtein`, the classic row-DP algorithm; the similarity
/// tier only runs on lines within the 1,000-char anchor limit).
#[must_use]
pub fn levenshtein_distance(a: &str, b: &str) -> usize {
    strsim::levenshtein(a, b)
}

/// Validate the tolerant-match bounds before any tolerant tier runs
/// — anchor ≤ 1,000 chars / ≤ 20 lines, file ≤ 1,000 lines.
/// Loud `AnchorOutOfBounds`, never a silent fallback.
fn check_tolerant_bounds(text: &str, anchor: &str) -> Result<(), LineEditError> {
    let anchor_chars = anchor.chars().count();
    if anchor_chars > limits::ANCHOR_MAX_CHARS {
        return Err(LineEditError::AnchorOutOfBounds {
            used: anchor_chars,
            limit: limits::ANCHOR_MAX_CHARS,
            limit_kind: LimitKind::AnchorTooLong,
        });
    }
    let anchor_lines = anchor
        .chars()
        .filter(|c| *c == '\n')
        .count()
        .saturating_add(1);
    if anchor_lines > limits::ANCHOR_MAX_LINES {
        return Err(LineEditError::AnchorOutOfBounds {
            used: anchor_lines,
            limit: limits::ANCHOR_MAX_LINES,
            limit_kind: LimitKind::AnchorTooManyLines,
        });
    }
    let file_lines = line_count(text);
    if file_lines > limits::FILE_MAX_LINES {
        return Err(LineEditError::AnchorOutOfBounds {
            used: file_lines,
            limit: limits::FILE_MAX_LINES,
            limit_kind: LimitKind::FileTooLarge,
        });
    }
    Ok(())
}

/// Every line whose content contains the anchor, in document order.
fn anchor_matches(text: &str, anchor: &str) -> Vec<AmbiguityCandidate> {
    let mut matches: Vec<AmbiguityCandidate> = Vec::new();
    // Normalize the anchor's own EOL to LF so an LF anchor (or one
    // carrying a stray `\r`) compares against LF-normalized line content
    // the anchor and the line content must not disagree on
    // line endings alone, or a CRLF document rejects every LF anchor with
    // `AnchorNotFound`.
    let anchor = anchor.replace("\r\n", "\n");
    for (index, (start, end)) in byte_ranges(text).into_iter().enumerate() {
        // The line's content without its full terminator (the range
        // includes the `\n` of every terminated line); a CRLF terminator
        // also drops the `\r` so content matches an LF anchor.
        let terminated = end < text.len() || text.ends_with('\n');
        let content_end = if terminated {
            terminated_content_end(text, end)
        } else {
            end
        };
        let content = &text[start..content_end];
        if content.contains(&anchor) {
            matches.push(AmbiguityCandidate {
                line: index + 1,
                content: content.to_string(),
            });
        }
    }
    matches
}

/// The byte index where a line's content ends, excluding its full
/// terminator. `end` includes the `\n` of every terminated line; for a
/// CRLF terminator the `\r` is excluded too.
fn terminated_content_end(text: &str, end: usize) -> usize {
    let bytes = text.as_bytes();
    if end >= 2 && bytes[end - 2] == b'\r' && bytes[end - 1] == b'\n' {
        end - 2
    } else {
        end - 1
    }
}

/// The document's native EOL: `"\r\n"` when the text contains a CRLF
/// line ending, else `"\n"`. Edits normalize incoming anchor
/// and content to this scheme and preserve it in the output — untouched
/// lines are never rewritten.
fn detect_eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Normalize every newline of `s` to `eol` (CRLF-aware): `\r\n` and bare
/// `\n` both become the document's native EOL.
fn normalize_newlines(s: &str, eol: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', eol)
}

/// The 1-based line number the anchor uniquely matches.
fn anchor_line(text: &str, anchor: &str) -> Result<usize, LineEditError> {
    let matches = anchor_matches(text, anchor);
    match matches.len() {
        0 => Err(anchor_not_found_error(text, anchor)),
        1 => Ok(matches[0].line),
        _ => Err(LineEditError::AmbiguousAnchor {
            anchor: anchor.to_string(),
            candidates: matches,
            hint: AMBIGUOUS_NEXT_ACTION,
        }),
    }
}

/// The 1-based line the number addresses.
fn number_line(text: &str, line: usize) -> Result<usize, LineEditError> {
    let total = line_count(text);
    if line == 0 || line > total {
        return Err(LineEditError::LineOutOfRange { line, total });
    }
    Ok(line)
}

/// The document's line count: `\n`-separated lines. A single trailing
/// `\n` does not create an extra empty line (`"a\nb\n"` is two
/// lines), but every further blank line counts (`"a\n\n"` is two
/// lines: `a` and an empty line).
fn line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let newlines = text.bytes().filter(|b| *b == b'\n').count();
    if text.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    }
}

/// The byte ranges of every line: `[start, end)` where `end` includes
/// the line's terminating `\n` when present. The final line has no
/// terminator when the text does not end with `\n`.
///
/// THE one line-model splitter: the line-edit ops, the
/// `<details>` scanner, and the edit batch all read ranges from here, so
/// the terminator policy — `[start, end)` semantics, the last line
/// without `\n` — can never diverge between the read surface and the
/// edit surface.
pub(crate) fn byte_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push((start, index + 1));
            start = index + 1;
        }
    }
    if start < text.len() {
        ranges.push((start, text.len()));
    }
    ranges
}

/// One line's classification for the blank-separation guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    /// A blank (empty) line outside any fenced block.
    Blank,
    /// An opening fence line of a fenced code block.
    FenceOpen,
    /// A closing fence line of a fenced code block.
    FenceClose,
    /// A line inside a fenced code block (blank-looking lines inside a
    /// fence are code content, never separators).
    FenceContent,
    /// A list-item line (a marker followed by whitespace or the end of
    /// the line).
    List,
    /// The header row of a GFM table.
    TableTop,
    /// The delimiter or a middle data row of a GFM table.
    TableRow,
    /// The last row of a GFM table.
    TableBottom,
    /// Anything else (prose, headings, blockquotes, …).
    Other,
}

/// The blank-separation scan of a document: per-line kinds plus the
/// 0-based indices of the separator blanks.
struct BlankScan {
    /// Per-line [`LineKind`], in document order.
    kinds: Vec<LineKind>,
    /// 0-based indices of blank lines whose removal would merge a
    /// fenced block, list, or table into adjacent content.
    protected: Vec<usize>,
}

/// The leading fence run of a line, when it is one: `(len, char, only
/// whitespace after)` — up to three spaces of indent, then a run of at
/// least three backticks or tildes. A run with only whitespace after it
/// can close a fence; an opening fence may carry an info string.
fn fence_run(line: &str) -> Option<(usize, char, bool)> {
    let indent = line.len() - line.trim_start().len();
    if indent > 3 {
        return None;
    }
    let rest = line.trim_start();
    let ch = rest.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    // `` ` `` and `~` are single bytes, so the char count is a byte
    // index.
    let run_len = rest.chars().take_while(|c| *c == ch).count();
    if run_len < 3 {
        return None;
    }
    Some((run_len, ch, rest[run_len..].trim().is_empty()))
}

/// The trimmed cells of a table line (split on `|`; the outer empties
/// that leading/trailing pipes produce are dropped).
fn cells(line: &str) -> Vec<&str> {
    let mut out: Vec<&str> = line.split('|').map(str::trim).collect();
    if line.starts_with('|') && out.first().is_some_and(|cell| cell.is_empty()) {
        out.remove(0);
    }
    if line.ends_with('|') && out.last().is_some_and(|cell| cell.is_empty()) {
        out.pop();
    }
    out
}

/// Whether a line is a GFM table delimiter row: at least one `|` and
/// every cell is a run of dashes, optionally framed by alignment
/// colons.
fn is_delimiter_line(line: &str) -> bool {
    if !line.contains('|') {
        return false;
    }
    cells(line).iter().all(|cell| {
        let inner = cell.trim().trim_matches(':');
        !inner.is_empty() && inner.chars().all(|c| c == '-')
    })
}

/// Whether a line is a list item: a bullet (`-`, `*`, `+`) or a
/// numbered marker (`1.`, `1)`) followed by whitespace or the end of
/// the line (leading indentation allowed) — the same shape the list
/// edit ops write.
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

/// Classify every line and compute the separator blanks.
/// Fences are scanned statefully (an opening fence of length N closes
/// only on a same-char run of at least N with only whitespace after);
/// tables are delimiter-anchored (a delimiter row directly under a
/// pipe-carrying header starts a table run); list items are marker
/// lines. A blank line is a **separator** when it is adjacent (in the
/// non-blank sense) to a fence line or a table top/bottom, or when
/// exactly one of its non-blank neighbors is a list item line — a
/// blank between two items of one list is an internal gap, not a
/// separator.
fn classify_lines(text: &str) -> BlankScan {
    let ranges = byte_ranges(text);
    let contents: Vec<&str> = ranges
        .iter()
        .map(|(start, end)| {
            let terminated = *end < text.len() || text.ends_with('\n');
            let content_end = if terminated { *end - 1 } else { *end };
            &text[*start..content_end]
        })
        .collect();
    let mut kinds = vec![LineKind::Other; contents.len()];

    // Fences: a stateful scan; fence lines and their content shadow
    // every other classification.
    let mut open_fence: Option<(usize, char)> = None;
    for (i, line) in contents.iter().enumerate() {
        if let Some((len, ch)) = open_fence {
            if let Some((run, run_ch, only_ws)) = fence_run(line)
                && run_ch == ch
                && run >= len
                && only_ws
            {
                kinds[i] = LineKind::FenceClose;
                open_fence = None;
            } else {
                kinds[i] = LineKind::FenceContent;
            }
            continue;
        }
        if let Some((len, ch, _)) = fence_run(line) {
            kinds[i] = LineKind::FenceOpen;
            open_fence = Some((len, ch));
        }
    }

    // Tables: delimiter-anchored runs.
    let mut i = 1usize;
    while i < contents.len() {
        if kinds[i] == LineKind::Other
            && is_delimiter_line(contents[i])
            && contents[i - 1].contains('|')
            && cells(contents[i - 1]).len() == cells(contents[i]).len()
        {
            kinds[i - 1] = LineKind::TableTop;
            kinds[i] = LineKind::TableRow;
            let mut j = i + 1;
            while j < contents.len() && kinds[j] == LineKind::Other && contents[j].contains('|') {
                kinds[j] = LineKind::TableRow;
                j += 1;
            }
            kinds[j - 1] = LineKind::TableBottom;
            i = j;
        } else {
            i += 1;
        }
    }

    // List items: marker lines.
    for (i, line) in contents.iter().enumerate() {
        if kinds[i] == LineKind::Other && is_list_line(line) {
            kinds[i] = LineKind::List;
        }
    }

    // Blanks (outside fences — a blank-looking line inside a fence is
    // FenceContent and was classified above).
    for (i, line) in contents.iter().enumerate() {
        if kinds[i] == LineKind::Other && line.trim().is_empty() {
            kinds[i] = LineKind::Blank;
        }
    }

    // The separator blanks.
    let mut protected = Vec::new();
    for i in 0..contents.len() {
        if kinds[i] != LineKind::Blank {
            continue;
        }
        let prev = (0..i).rev().find(|j| kinds[*j] != LineKind::Blank);
        let next = (i + 1..contents.len()).find(|j| kinds[*j] != LineKind::Blank);
        let is_list = |j: usize| kinds[j] == LineKind::List;
        let list_edge = prev.is_some_and(is_list) != next.is_some_and(is_list);
        let block_edge = [prev, next].into_iter().flatten().any(|j| {
            matches!(
                kinds[j],
                LineKind::FenceOpen
                    | LineKind::FenceClose
                    | LineKind::TableTop
                    | LineKind::TableBottom
            )
        });
        if list_edge || block_edge {
            protected.push(i);
        }
    }
    BlankScan { kinds, protected }
}

/// The nearest non-blank line index before `i`, or `None`.
fn prev_nonblank(scan: &BlankScan, i: usize) -> Option<usize> {
    (0..i).rev().find(|j| scan.kinds[*j] != LineKind::Blank)
}

/// The nearest non-blank line index after `i`, or `None`.
fn next_nonblank(scan: &BlankScan, i: usize) -> Option<usize> {
    (i + 1..scan.kinds.len()).find(|j| scan.kinds[*j] != LineKind::Blank)
}

/// Whether a line kind is a fence/table boundary (the kinds whose
/// separator blank must never be bypassed).
const fn is_hard_boundary(kind: LineKind) -> bool {
    matches!(
        kind,
        LineKind::FenceOpen | LineKind::FenceClose | LineKind::TableTop | LineKind::TableBottom
    )
}

/// The blank-separation guard for [`line_insert`]: a
/// non-blank line inserted directly against a fence/list/table
/// boundary would strip the block of its blank-line separation
/// (MD031/MD032/MD058) — reject with a clear error.
///
/// Inserts inside a block (after an opening fence, before a closing
/// fence, between list items, between table rows) stay legal; a
/// blank-line insert (empty content) never triggers the guard.
fn guard_insert(
    scan: &BlankScan,
    target: usize,
    position: InsertPosition,
) -> Result<(), LineEditError> {
    let kind = scan.kinds[target - 1];
    let fail = |detail: &str| {
        Err(LineEditError::BlankSeparationGuard {
            line: target,
            detail: detail.to_string(),
        })
    };
    match position {
        InsertPosition::After => match kind {
            LineKind::FenceClose => fail("the closing fence of a fenced code block"),
            LineKind::TableBottom => fail("the last row of a table"),
            LineKind::Blank if scan.protected.contains(&(target - 1)) => {
                // The line lands between the separator blank and the
                // content below it: legal only when that content is
                // prose — a fence/table boundary or a list item on the
                // other side would lose its blank line.
                match next_nonblank(scan, target - 1).map(|j| scan.kinds[j]) {
                    Some(next) if is_hard_boundary(next) || next == LineKind::List => fail(
                        "the blank line that separates a fenced block, list, or table from its neighbors",
                    ),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        },
        InsertPosition::Before => match kind {
            LineKind::FenceOpen => fail("the opening fence of a fenced code block"),
            LineKind::TableTop => fail("the header row of a table"),
            LineKind::List => {
                // Only the list's first item is a boundary: content
                // directly before it strips the list of its preceding
                // blank line (MD032). A later item absorbs the insert
                // as a lazy continuation.
                let prev = prev_nonblank(scan, target - 1);
                if prev.is_none_or(|j| scan.kinds[j] != LineKind::List) {
                    fail("the first item of a list")
                } else {
                    Ok(())
                }
            }
            LineKind::Blank if scan.protected.contains(&(target - 1)) => {
                // The line lands between the content above and the
                // separator blank: legal when the content above is
                // prose or a list item (lazy continuation) — a
                // fence/table boundary above would lose its blank.
                match prev_nonblank(scan, target - 1).map(|j| scan.kinds[j]) {
                    Some(prev) if is_hard_boundary(prev) => fail(
                        "the blank line that separates a fenced block, list, or table from its neighbors",
                    ),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        },
    }
}

/// The blank-separation guard for [`line_remove`] / [`line_replace`]
/// — removing a separator blank (or replacing it with
/// content) merges the block into adjacent content — reject. `None`
/// `replacement` is a removal; a replacement that keeps the line blank
/// (empty content) is a no-op-shaped edit and stays legal.
fn guard_remove_or_replace(
    scan: &BlankScan,
    target: usize,
    replacement: Option<&str>,
) -> Result<(), LineEditError> {
    if scan.kinds[target - 1] == LineKind::Blank
        && scan.protected.contains(&(target - 1))
        && replacement.is_none_or(|content| !content.is_empty())
    {
        return Err(LineEditError::BlankSeparationGuard {
            line: target,
            detail:
                "the blank line that separates a fenced block, list, or table from its neighbors"
                    .to_string(),
        });
    }
    Ok(())
}

/// Insert `content` (one or more lines) after or before the resolved
/// target line. Everything outside the inserted block is byte-identical.
///
/// # Errors
///
/// The [`LineEditError`]s of [`resolve_line`], plus
/// [`LineEditError::BlankSeparationGuard`] when the insert would strip
/// a fenced block, list, or table of its blank-line separation.
pub fn line_insert(
    text: &str,
    anchor: Option<&str>,
    line: Option<usize>,
    content: &str,
    position: InsertPosition,
) -> Result<String, LineEditError> {
    let target = resolve_line(text, anchor, line)?;
    let ranges = byte_ranges(text);
    let (start, end) = ranges[target - 1];
    // Normalize the inserted block to the document's native EOL: content
    // lines, exactly one trailing newline (a caller-supplied trailing
    // newline is not doubled). In a CRLF document the inserted block and
    // its terminator use `\r\n` so the output keeps one EOL scheme and
    // untouched lines are never rewritten.
    let eol = detect_eol(text);
    let block = content.strip_suffix('\n').unwrap_or(content);
    let block = normalize_newlines(block, eol);
    // A non-blank insert against a block boundary is
    // rejected (a blank-line insert is always legal).
    if !block.trim().is_empty() {
        guard_insert(&classify_lines(text), target, position)?;
    }
    let mut out = String::with_capacity(text.len() + block.len() + eol.len());
    match position {
        InsertPosition::After => {
            out.push_str(&text[..end]);
            if end == text.len() && !text.ends_with('\n') {
                // The final line has no terminator: terminate it first,
                // then the block.
                out.push_str(eol);
            }
            out.push_str(&block);
            out.push_str(eol);
            out.push_str(&text[end..]);
        }
        InsertPosition::Before => {
            out.push_str(&text[..start]);
            out.push_str(&block);
            out.push_str(eol);
            out.push_str(&text[start..]);
        }
    }
    Ok(out)
}

/// Replace the resolved target line's full content with `content`
/// (multi-line allowed). The line's termination scheme is preserved: a
/// line that ended with `\n` keeps its `\n`, the final unterminated
/// line stays unterminated.
///
/// # Errors
///
/// The [`LineEditError`]s of [`resolve_line`], plus
/// [`LineEditError::BlankSeparationGuard`] when the replacement would
/// fill a separator blank.
pub fn line_replace(
    text: &str,
    anchor: Option<&str>,
    line: Option<usize>,
    content: &str,
) -> Result<String, LineEditError> {
    let target = resolve_line(text, anchor, line)?;
    let ranges = byte_ranges(text);
    let (start, end) = ranges[target - 1];
    let terminated = end < text.len() || text.ends_with('\n');
    // Normalize the replacement to the document's native EOL so the
    // replacement's terminator matches the line it replaces (a CRLF line
    // keeps `\r\n`, unchanged; untouched lines are never rewritten).
    let eol = detect_eol(text);
    let replacement = content.strip_suffix('\n').unwrap_or(content);
    let replacement = normalize_newlines(replacement, eol);
    // Filling a separator blank merges the block into
    // adjacent content — reject.
    guard_remove_or_replace(&classify_lines(text), target, Some(replacement.as_str()))?;
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(&replacement);
    if terminated {
        out.push_str(eol);
    }
    out.push_str(&text[end..]);
    Ok(out)
}

/// Remove the resolved target line entirely (its content and its
/// terminator). Everything outside the line is byte-identical.
///
/// # Errors
///
/// The [`LineEditError`]s of [`resolve_line`], plus
/// [`LineEditError::BlankSeparationGuard`] when the line is a
/// separator blank.
pub fn line_remove(
    text: &str,
    anchor: Option<&str>,
    line: Option<usize>,
) -> Result<String, LineEditError> {
    let target = resolve_line(text, anchor, line)?;
    let ranges = byte_ranges(text);
    let (start, end) = ranges[target - 1];
    // Removing a separator blank merges the block into
    // adjacent content — reject.
    guard_remove_or_replace(&classify_lines(text), target, None)?;
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    out.push_str(&text[end..]);
    Ok(out)
}
