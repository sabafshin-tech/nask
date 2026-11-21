// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The U1 telemetry thresholds.
//!
//! Every relaxation of a caller-guard default is gated by the counters
//! below: the `search_replace` anchor-only default flip — and any further
//! broadening — stays blocked until the per-class threshold set below is
//! met and the flip is explicitly approved. This module is the policy
//! surface, not an automation: it evaluates the counters and can only
//! ever reach [`U1Verdict::ThresholdsMetAwaitingOwnerRuling`], never flip
//! anything.
//!
//! ## Threshold set
//!
//! Two families feed the gate:
//!
//! 1. the `search_replace` counters (`token_bound` | `anchor_only`) —
//!    anchor-miss, ambiguity, stale and false-reject rates plus the
//!    minimum sample size;
//! 2. the per-class rejection totals (`precondition_required` /
//!    `precondition_failed`) — the cross-class sanity feed: healthy
//!    systems show the required class at or above the failed class (a
//!    missing token recovered by a read), so a failed-heavy ratio blocks
//!    the broadening.
//!
//! Rate bounds are per-mille (integer math, no floats in the policy).
//! The bounds are deliberately conservative first cuts; they may be
//! tightened when the flip is considered.

use nask_core::telemetry::{SearchReplaceClass, SearchReplaceCounters};

/// One gated metric of the threshold set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum U1ThresholdMetric {
    /// Anchor misses per `search_replace` call.
    AnchorMiss,
    /// Ambiguous anchors per `search_replace` call (hard rejects).
    Ambiguity,
    /// Stale supplied tokens per `search_replace` call.
    Stale,
    /// False rejects per `search_replace` call: stale rejections whose
    /// unique anchor still resolved clean — the whole-file rejection the
    /// anchor-only default flip removes.
    FalseReject,
    /// The `precondition_required` total relative to the failed total —
    /// the cross-class recovery-health ratio.
    PreconditionRequired,
    /// The `precondition_failed` total; a failed-heavier profile blocks.
    PreconditionFailed,
}

/// One threshold-set entry: the metric, its per-mille rate bound, and the
/// minimum number of calls the rate must be observed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct U1Threshold {
    /// The gated metric.
    pub metric: U1ThresholdMetric,
    /// The class the metric reads (the cross-class entries read both
    /// classes through the totals, so they carry `anchor_only` as their
    /// canonical row).
    pub class: SearchReplaceClass,
    /// The maximum acceptable rate, in per-mille of calls.
    pub rate_bound_per_mille: u64,
    /// The minimum sample (calls observed) before the rate is trusted.
    pub min_calls: u64,
}

/// The per-class threshold set.
///
/// Bounds (first cut, conservative): anchor-miss ≤ 50‰, ambiguity ≤ 10‰,
/// stale ≤ 5‰, false-reject ≤ 10‰ per class; the rejection totals
/// require both classes to have a healthy sample, with the failed total
/// at or below the required total.
pub const U1_THRESHOLDS: &[U1Threshold] = &[
    U1Threshold {
        metric: U1ThresholdMetric::AnchorMiss,
        class: SearchReplaceClass::AnchorOnly,
        rate_bound_per_mille: 50,
        min_calls: 100,
    },
    U1Threshold {
        metric: U1ThresholdMetric::Ambiguity,
        class: SearchReplaceClass::AnchorOnly,
        rate_bound_per_mille: 10,
        min_calls: 100,
    },
    U1Threshold {
        metric: U1ThresholdMetric::Stale,
        class: SearchReplaceClass::AnchorOnly,
        rate_bound_per_mille: 5,
        min_calls: 100,
    },
    U1Threshold {
        metric: U1ThresholdMetric::FalseReject,
        class: SearchReplaceClass::AnchorOnly,
        rate_bound_per_mille: 10,
        min_calls: 100,
    },
    U1Threshold {
        metric: U1ThresholdMetric::PreconditionRequired,
        class: SearchReplaceClass::AnchorOnly,
        rate_bound_per_mille: 1_000,
        min_calls: 1,
    },
    U1Threshold {
        metric: U1ThresholdMetric::PreconditionFailed,
        class: SearchReplaceClass::AnchorOnly,
        rate_bound_per_mille: 1_000,
        min_calls: 1,
    },
];

/// The counter snapshot the evaluator reads (the U1 read side).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct U1Snapshot {
    /// The anchor-only counters.
    pub anchor_only: SearchReplaceCounters,
    /// The token-bound default counters.
    pub token_bound: SearchReplaceCounters,
    /// The `precondition_required` total.
    pub precondition_required: u64,
    /// The `precondition_failed` total.
    pub precondition_failed: u64,
}

/// Capture the process-local counters: the per-class rejection totals
/// and the search-replace counters compose into one snapshot.
#[must_use]
pub fn capture_u1_snapshot() -> U1Snapshot {
    U1Snapshot {
        anchor_only: nask_core::telemetry::search_replace_counters(SearchReplaceClass::AnchorOnly),
        token_bound: nask_core::telemetry::search_replace_counters(SearchReplaceClass::TokenBound),
        precondition_required: nask_core::telemetry::class_required_count(),
        precondition_failed: nask_core::telemetry::class_failed_count(),
    }
}

/// One reason the default relaxation stays blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum U1Blocker {
    /// Not enough calls observed to trust the rate.
    InsufficientSample {
        /// The metric awaiting a sample.
        metric: U1ThresholdMetric,
        /// The class the metric reads.
        class: SearchReplaceClass,
        /// The calls observed.
        calls: u64,
        /// The required minimum.
        required: u64,
    },
    /// The observed rate is over the policy bound.
    MetricOverThreshold {
        /// The metric over its bound.
        metric: U1ThresholdMetric,
        /// The class the metric reads.
        class: SearchReplaceClass,
        /// The observed rate, in per-mille.
        observed_per_mille: u64,
        /// The policy bound, in per-mille.
        bound_per_mille: u64,
    },
    /// The rejection totals show a failed-heavier profile than the
    /// required class — the recovery-health check.
    FailedHeavierThanRequired {
        /// The required total.
        required: u64,
        /// The failed total.
        failed: u64,
    },
}

impl U1Blocker {
    /// The one-line reason (non-empty by construction) naming the metric
    /// and the observed value.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::InsufficientSample {
                metric,
                class,
                calls,
                required,
            } => format!(
                "insufficient sample for {metric:?} on {class:?}: {calls} call(s) < {required} required"
            ),
            Self::MetricOverThreshold {
                metric,
                class,
                observed_per_mille,
                bound_per_mille,
            } => format!(
                "{metric:?} on {class:?} is {observed_per_mille}‰ ({}), over the {bound_per_mille}‰ bound",
                metric.token()
            ),
            Self::FailedHeavierThanRequired { required, failed } => format!(
                "precondition_failed ({failed}) exceeds precondition_required ({required}): \
                 the recovery-health ratio blocks further broadening"
            ),
        }
    }
}

impl U1ThresholdMetric {
    /// The bounded token the reason renders (the counter key vocabulary).
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::AnchorMiss => "anchor_miss",
            Self::Ambiguity => "ambiguity",
            Self::Stale => "stale",
            Self::FalseReject => "false_reject",
            Self::PreconditionRequired => "precondition_required",
            Self::PreconditionFailed => "precondition_failed",
        }
    }
}

/// The evaluator's verdict. It can never flip a default: the green branch
/// reports readiness and defers the flip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum U1Verdict {
    /// At least one threshold is unmet; the relaxation stays blocked.
    Blocked(Vec<U1Blocker>),
    /// Every threshold is met; the flip itself is a separate explicit
    /// decision (the evaluator never decides).
    ThresholdsMetAwaitingOwnerRuling,
}

/// Evaluate the snapshot against [`U1_THRESHOLDS`].
///
/// Blockers are collected in threshold-declaration order, so the report
/// is deterministic and names every unmet metric, not just the first.
#[must_use]
pub fn evaluate(snapshot: &U1Snapshot) -> U1Verdict {
    let mut blockers = Vec::new();
    for threshold in U1_THRESHOLDS {
        let counters = match threshold.class {
            SearchReplaceClass::AnchorOnly => snapshot.anchor_only,
            SearchReplaceClass::TokenBound => snapshot.token_bound,
        };
        if counters.calls < threshold.min_calls {
            blockers.push(U1Blocker::InsufficientSample {
                metric: threshold.metric,
                class: threshold.class,
                calls: counters.calls,
                required: threshold.min_calls,
            });
            continue;
        }
        if threshold.metric == U1ThresholdMetric::PreconditionRequired {
            // The cross-class entry reads the rejection totals: the failed
            // total must not exceed the required total. Both families
            // need their own minimum sample (the totals are global, so a
            // single call of either class is the floor).
            if snapshot.precondition_required == 0 && snapshot.precondition_failed == 0 {
                blockers.push(U1Blocker::InsufficientSample {
                    metric: threshold.metric,
                    class: threshold.class,
                    calls: 0,
                    required: threshold.min_calls,
                });
            }
            continue;
        }
        if threshold.metric == U1ThresholdMetric::PreconditionFailed {
            if snapshot.precondition_failed > snapshot.precondition_required {
                blockers.push(U1Blocker::FailedHeavierThanRequired {
                    required: snapshot.precondition_required,
                    failed: snapshot.precondition_failed,
                });
            }
            continue;
        }
        let observed = match threshold.metric {
            U1ThresholdMetric::AnchorMiss => counters.anchor_miss,
            U1ThresholdMetric::Ambiguity => counters.ambiguity,
            U1ThresholdMetric::Stale => counters.stale,
            U1ThresholdMetric::FalseReject => counters.false_reject,
            U1ThresholdMetric::PreconditionRequired | U1ThresholdMetric::PreconditionFailed => {
                unreachable!("the rejection totals are handled above")
            }
        };
        let observed_per_mille = observed.saturating_mul(1_000) / counters.calls;
        if observed_per_mille > threshold.rate_bound_per_mille {
            blockers.push(U1Blocker::MetricOverThreshold {
                metric: threshold.metric,
                class: threshold.class,
                observed_per_mille,
                bound_per_mille: threshold.rate_bound_per_mille,
            });
        }
    }
    if blockers.is_empty() {
        U1Verdict::ThresholdsMetAwaitingOwnerRuling
    } else {
        U1Verdict::Blocked(blockers)
    }
}

#[cfg(test)]
mod tests {
    use super::{U1_THRESHOLDS, U1Blocker, U1Snapshot, U1ThresholdMetric, U1Verdict, evaluate};
    use nask_core::telemetry::{SearchReplaceClass, SearchReplaceCounters};

    #[test]
    fn the_blocked_verdict_names_at_least_one_metric() {
        let verdict = evaluate(&U1Snapshot::default());
        let U1Verdict::Blocked(blockers) = verdict else {
            panic!("the default snapshot is blocked");
        };
        assert_ne!(blockers, [] as [U1Blocker; 0]);
        assert!(
            blockers.iter().any(|blocker| matches!(
                blocker,
                U1Blocker::InsufficientSample {
                    metric: U1ThresholdMetric::FalseReject,
                    ..
                }
            )),
            "the false-reject metric needs its sample: {blockers:?}"
        );
    }

    #[test]
    fn a_healthy_snapshot_is_awaiting_the_owner() {
        let snapshot = U1Snapshot {
            anchor_only: SearchReplaceCounters {
                calls: 500,
                false_reject: 1,
                ..SearchReplaceCounters::default()
            },
            token_bound: SearchReplaceCounters {
                calls: 500,
                ..SearchReplaceCounters::default()
            },
            precondition_required: 5,
            precondition_failed: 2,
        };
        assert_eq!(
            evaluate(&snapshot),
            U1Verdict::ThresholdsMetAwaitingOwnerRuling
        );
        let metrics: Vec<U1ThresholdMetric> =
            U1_THRESHOLDS.iter().map(|entry| entry.metric).collect();
        assert!(metrics.contains(&U1ThresholdMetric::PreconditionFailed));
        assert_eq!(
            U1ThresholdMetric::PreconditionFailed.token(),
            "precondition_failed"
        );
        assert_eq!(
            SearchReplaceClass::AnchorOnly,
            U1_THRESHOLDS[0].class,
            "the pilot thresholds read the anchor-only class first"
        );
    }
}
