// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Local edit-outcome telemetry: one bounded event per edit call,
//! rendered as a single JSON line on stderr — the local-only
//! channel (MCP logging is stderr by convention; CLI notes ride stderr
//! too). The event carries CLASSIFICATION METADATA ONLY: the tool name,
//! the match classification, the healing flag, and the target's kind
//! vocabulary token. Never document content, never paths with user
//! text, never secrets — the field set is fixed and each value is a
//! short enum token, so the event is bounded by construction.
//!
//! This is the local tuning surface for the fuzzy-threshold work; it is
//! NOT a streaming feed and it ships nothing off-machine.

use serde::Serialize;

/// The one edit-outcome event schema: `editToolOutcome` with exactly six
/// bounded metadata fields.
///
/// The sixth field is the bounded precondition class:
/// `precondition_required` when a mutation was rejected for a missing
/// token, `precondition_failed` when a supplied token was stale, `none`
/// otherwise. The per-class counters feed the threshold tuning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EditOutcomeEvent {
    /// The event name, constant `editToolOutcome`.
    pub event: &'static str,
    /// The tool that ran (the MCP name; the CLI command mirrors it).
    pub tool: String,
    /// The match classification: `exact | whitespace | similarity |
    /// healed`, or `none` for a rejected batch (the explicit failure
    /// outcome of the taxonomy).
    pub match_kind: String,
    /// Whether the healing pass repaired the edit. Reserved: no caller
    /// produces `true` yet.
    pub did_heal: bool,
    /// The target-kind token: `doc | issue | archived | plain`.
    pub doc_type: String,
    /// The bounded precondition class: `precondition_required` |
    /// `precondition_failed`, or `none` when no precondition rejected
    /// the call.
    pub class: String,
}

/// Per-class precondition counters: process-local atomics bumped at
/// every typed precondition emission. Bounded by the class vocabulary;
/// never carries content.
static CLASS_REQUIRED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CLASS_FAILED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The `precondition_required` counter total.
#[must_use]
pub fn class_required_count() -> u64 {
    CLASS_REQUIRED_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The `precondition_failed` counter total.
#[must_use]
pub fn class_failed_count() -> u64 {
    CLASS_FAILED_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The `none` class token: no precondition rejected the call.
pub const CLASS_NONE: &str = "none";

impl EditOutcomeEvent {
    /// Render the event as its single-line JSON wire form (the form
    /// written to stderr and asserted by the tuning harness).
    #[must_use]
    pub fn render(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Classify a successful unified edit into its telemetry event, write
/// it to stderr, and return the rendered line (test observability).
#[must_use]
pub fn edit_outcome(tool: &str, result: &crate::unified::UnifiedEditResult) -> String {
    let event = EditOutcomeEvent {
        event: "editToolOutcome",
        tool: tool.to_string(),
        match_kind: result.match_kind.as_str().to_string(),
        did_heal: result.did_heal,
        doc_type: result.target.wire_name().to_string(),
        class: CLASS_NONE.to_string(),
    };
    emit(&event)
}

/// The rejected-batch event: a failure is an explicit
/// `match_kind: "none"` outcome — write it to stderr and return the
/// rendered line.
#[must_use]
pub fn edit_outcome_rejected(tool: &str, doc_type: &str) -> String {
    let event = EditOutcomeEvent {
        event: "editToolOutcome",
        tool: tool.to_string(),
        match_kind: "none".to_string(),
        did_heal: false,
        doc_type: doc_type.to_string(),
        class: CLASS_NONE.to_string(),
    };
    emit(&event)
}

/// The typed precondition rejection: the event carries the bounded
/// `class` token (`precondition_required` | `precondition_failed`) and
/// bumps the per-class counter for the threshold tuning. Emitted at
/// every mutating seam that can reject a precondition.
#[must_use]
pub fn edit_outcome_precondition(
    tool: &str,
    doc_type: &str,
    error: &crate::mutation::PreconditionError,
) -> String {
    match error {
        crate::mutation::PreconditionError::Required { .. } => {
            CLASS_REQUIRED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        crate::mutation::PreconditionError::Failed { .. } => {
            CLASS_FAILED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let event = EditOutcomeEvent {
        event: "editToolOutcome",
        tool: tool.to_string(),
        match_kind: "none".to_string(),
        did_heal: false,
        doc_type: doc_type.to_string(),
        class: error.class().to_string(),
    };
    emit(&event)
}

/// The typed precondition carried by a unified-edit error, wherever the
/// per-domain seams put it: the ONE class extraction every emission site
/// shares.
#[must_use]
pub const fn precondition_of(
    error: &crate::unified::UnifiedEditError,
) -> Option<&crate::mutation::PreconditionError> {
    match error {
        crate::unified::UnifiedEditError::Precondition(precondition) => Some(precondition),
        _ => None,
    }
}

/// The bounded class token of a unified-edit error: the typed
/// precondition's class when the error carries one, else the class the
/// version gate stamped on a rejected envelope (the per-op verdict
/// seams — element ops, line ops).
#[must_use]
pub fn class_of(error: &crate::unified::UnifiedEditError) -> Option<&str> {
    if let Some(precondition) = precondition_of(error) {
        return Some(precondition.class());
    }
    if let crate::unified::UnifiedEditError::Rejected(rejection) = error {
        return rejection.class.as_deref();
    }
    None
}

/// Emit the ONE event for a unified-edit outcome: success classifies the
/// match; a typed precondition rejection carries its bounded class (and
/// bumps the tuning counter); every other rejection is the explicit
/// `match_kind: "none"` outcome. The one-event-per-call contract lives
/// here so every mutating seam (splices, element ops, line ops) shares
/// it.
#[must_use]
pub fn edit_outcome_classified(
    tool: &str,
    doc_type: &str,
    outcome: Result<&crate::unified::UnifiedEditResult, &crate::unified::UnifiedEditError>,
) -> String {
    match outcome {
        Ok(result) => edit_outcome(tool, result),
        Err(error) => match (precondition_of(error), class_of(error)) {
            (Some(precondition), _) => edit_outcome_precondition(tool, doc_type, precondition),
            // A class-stamped rejection (the element/line per-op shape):
            // bump the counter and emit the bounded class.
            (None, Some(class)) => edit_outcome_class_token(tool, doc_type, class),
            (None, None) => edit_outcome_rejected(tool, doc_type),
        },
    }
}

/// The class-token emission: the counter bump + bounded class
/// for a rejection that carries its class as a token rather than a
/// [`crate::mutation::PreconditionError`] (the element/line per-op
/// verdict seams).
#[must_use]
pub fn edit_outcome_class_token(tool: &str, doc_type: &str, class: &str) -> String {
    match class {
        crate::mutation::REQUIRED_CLASS => {
            CLASS_REQUIRED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        crate::mutation::FAILED_CLASS => {
            CLASS_FAILED_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        _ => {}
    }
    let event = EditOutcomeEvent {
        event: "editToolOutcome",
        tool: tool.to_string(),
        match_kind: "none".to_string(),
        did_heal: false,
        doc_type: doc_type.to_string(),
        class: class.to_string(),
    };
    emit(&event)
}

// ---------------------------------------------------------------------------
// `search_replace` anchor-only counters
// ---------------------------------------------------------------------------

/// The declared guard class of a `search_replace` call: the token-bound
/// default and the anchor-only opt-out are tallied separately, so the
/// threshold tuning can compare the two regimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchReplaceClass {
    /// The default: the whole-file expect-version token is required.
    TokenBound,
    /// The explicit opt-out: the live unique anchor is the only
    /// freshness carrier.
    AnchorOnly,
}

impl SearchReplaceClass {
    /// The bounded class token for reporting.
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::TokenBound => "token_bound",
            Self::AnchorOnly => "anchor_only",
        }
    }

    /// Map the guard class onto the counter vocabulary (the `search_replace`
    /// surface only produces the two relaxed classes).
    #[must_use]
    pub const fn of(guard: crate::mutation::GuardClass) -> Self {
        match guard {
            crate::mutation::GuardClass::AnchorOnly => Self::AnchorOnly,
            _ => Self::TokenBound,
        }
    }
}

/// The bounded `search_replace` fault vocabulary: every value is a short
/// enum token — the counters never carry content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchReplaceFault {
    /// The anchor matched no line.
    AnchorMiss,
    /// The anchor matched several lines (a hard reject).
    Ambiguity,
    /// A supplied token no longer matched the target's current bytes.
    Stale,
    /// A stale rejection whose unique anchor still resolves clean
    /// against the live bytes — the whole-file false reject the
    /// anchor-only opt-out removes (the threshold quantity).
    FalseReject,
}

impl SearchReplaceFault {
    /// The bounded fault token for reporting.
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::AnchorMiss => "anchor_miss",
            Self::Ambiguity => "ambiguity",
            Self::Stale => "stale",
            Self::FalseReject => "false_reject",
        }
    }
}

/// A point-in-time snapshot of one class's `search_replace` counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchReplaceCounters {
    /// Calls made (successful or rejected).
    pub calls: u64,
    /// Anchor misses.
    pub anchor_miss: u64,
    /// Ambiguous anchors.
    pub ambiguity: u64,
    /// Stale supplied tokens.
    pub stale: u64,
    /// Stale rejections whose anchor still resolved clean.
    pub false_reject: u64,
}

impl SearchReplaceCounters {
    /// The fault total (all four fault counters summed).
    #[must_use]
    pub const fn faults(&self) -> u64 {
        self.anchor_miss + self.ambiguity + self.stale + self.false_reject
    }
}

/// The atomic cell set behind one class's counters.
struct SearchReplaceAtomics {
    calls: std::sync::atomic::AtomicU64,
    anchor_miss: std::sync::atomic::AtomicU64,
    ambiguity: std::sync::atomic::AtomicU64,
    stale: std::sync::atomic::AtomicU64,
    false_reject: std::sync::atomic::AtomicU64,
}

impl SearchReplaceAtomics {
    const fn new() -> Self {
        Self {
            calls: std::sync::atomic::AtomicU64::new(0),
            anchor_miss: std::sync::atomic::AtomicU64::new(0),
            ambiguity: std::sync::atomic::AtomicU64::new(0),
            stale: std::sync::atomic::AtomicU64::new(0),
            false_reject: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn record_call(&self) {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn record_fault(&self, fault: SearchReplaceFault) {
        let cell = match fault {
            SearchReplaceFault::AnchorMiss => &self.anchor_miss,
            SearchReplaceFault::Ambiguity => &self.ambiguity,
            SearchReplaceFault::Stale => &self.stale,
            SearchReplaceFault::FalseReject => &self.false_reject,
        };
        cell.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn snapshot(&self) -> SearchReplaceCounters {
        use std::sync::atomic::Ordering::Relaxed;
        SearchReplaceCounters {
            calls: self.calls.load(Relaxed),
            anchor_miss: self.anchor_miss.load(Relaxed),
            ambiguity: self.ambiguity.load(Relaxed),
            stale: self.stale.load(Relaxed),
            false_reject: self.false_reject.load(Relaxed),
        }
    }
}

static SEARCH_REPLACE_TOKEN_BOUND: SearchReplaceAtomics = SearchReplaceAtomics::new();
static SEARCH_REPLACE_ANCHOR_ONLY: SearchReplaceAtomics = SearchReplaceAtomics::new();

/// The counter cell set of one class (process-local statics, like the
/// precondition class counters).
fn search_replace_atomics(class: SearchReplaceClass) -> &'static SearchReplaceAtomics {
    match class {
        SearchReplaceClass::TokenBound => &SEARCH_REPLACE_TOKEN_BOUND,
        SearchReplaceClass::AnchorOnly => &SEARCH_REPLACE_ANCHOR_ONLY,
    }
}

/// Record one `search_replace` call on its declared class.
pub fn search_replace_call(class: SearchReplaceClass) {
    search_replace_atomics(class).record_call();
}

/// Record one `search_replace` fault on its declared class.
pub fn search_replace_fault(class: SearchReplaceClass, fault: SearchReplaceFault) {
    search_replace_atomics(class).record_fault(fault);
}

/// The per-class `search_replace` counter snapshot (anchor-miss,
/// ambiguity, stale, and false-reject rates per class).
#[must_use]
pub fn search_replace_counters(class: SearchReplaceClass) -> SearchReplaceCounters {
    search_replace_atomics(class).snapshot()
}

/// Write the event line to stderr (the local-only channel) and return
/// the rendered form.
fn emit(event: &EditOutcomeEvent) -> String {
    let line = event.render();
    eprintln!("{line}");
    line
}

#[cfg(test)]
mod tests {
    use super::{CLASS_NONE, EditOutcomeEvent, edit_outcome_rejected, emit};

    #[test]
    fn the_event_renders_one_bounded_json_line() {
        let event = EditOutcomeEvent {
            event: "editToolOutcome",
            tool: "edit".to_string(),
            match_kind: "similarity".to_string(),
            did_heal: false,
            doc_type: "doc".to_string(),
            class: CLASS_NONE.to_string(),
        };
        let line = emit(&event);
        assert!(!line.contains('\n'), "single line: {line}");
        assert_eq!(
            line,
            r#"{"event":"editToolOutcome","tool":"edit","match_kind":"similarity","did_heal":false,"doc_type":"doc","class":"none"}"#
        );
    }

    #[test]
    fn rejections_classify_as_none_and_carry_no_content() {
        let line = edit_outcome_rejected("edit", "issue");
        assert!(line.contains(r#""match_kind":"none""#), "{line}");
        assert!(line.contains(r#""doc_type":"issue""#), "{line}");
        assert!(
            !line.contains("body") && !line.contains("text"),
            "the event carries no content fields: {line}"
        );
    }
}
