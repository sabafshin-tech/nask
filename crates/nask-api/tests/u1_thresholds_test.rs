// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The U1 telemetry thresholds.
//!
//! The threshold set gates every default relaxation: the `search_replace`
//! anchor-only default flip and any further broadening stay blocked until
//! the thresholds below are met and the flip is explicitly approved.
//! These tests pin the policy mechanics: an empty or insufficient sample
//! blocks with its named reasons, an over-threshold metric blocks with
//! the metric named, an all-green sample still defers the flip (a
//! separate input the evaluator never makes), and the counter read side
//! is live (the per-class counters are readable).
#![expect(
    clippy::panic,
    reason = "the let-else probes panic on the wrong verdict by design"
)]

use nask_api::u1::{
    U1_THRESHOLDS, U1Blocker, U1Snapshot, U1ThresholdMetric, U1Verdict, capture_u1_snapshot,
    evaluate,
};
use nask_core::telemetry::{SearchReplaceClass, SearchReplaceCounters};

/// An empty snapshot: no calls observed — every threshold with a minimum
/// sample blocks on the sample size.
#[test]
fn an_empty_sample_blocks_the_relaxation_with_named_reasons() {
    let verdict = evaluate(&U1Snapshot::default());
    let U1Verdict::Blocked(blockers) = verdict else {
        panic!("an empty sample can never meet the thresholds: {verdict:?}");
    };
    assert!(
        blockers
            .iter()
            .any(|blocker| matches!(blocker, U1Blocker::InsufficientSample { .. })),
        "the empty sample blocks on sample size: {blockers:?}"
    );
    assert!(
        blockers.iter().all(|blocker| !blocker.reason().is_empty()),
        "every blocker names its reason: {blockers:?}"
    );
}

/// A sufficient sample with a metric over its threshold blocks, naming
/// the metric and the observed value.
#[test]
fn a_metric_over_its_threshold_blocks_with_the_metric_named() {
    let snapshot = U1Snapshot {
        anchor_only: SearchReplaceCounters {
            calls: 1_000,
            // 10% anchor misses, far over the policy bound.
            anchor_miss: 100,
            ..SearchReplaceCounters::default()
        },
        token_bound: SearchReplaceCounters {
            calls: 1_000,
            ..SearchReplaceCounters::default()
        },
        // The per-class rejection counters, ample sample.
        precondition_required: 10,
        precondition_failed: 3,
    };
    let U1Verdict::Blocked(blockers) = evaluate(&snapshot) else {
        panic!("an over-threshold metric must block");
    };
    assert!(
        blockers.iter().any(|blocker| matches!(
            blocker,
            U1Blocker::MetricOverThreshold {
                class: SearchReplaceClass::AnchorOnly,
                metric: U1ThresholdMetric::AnchorMiss,
                ..
            }
        )),
        "the anchor-miss metric is named with its class: {blockers:?}"
    );
    assert!(
        blockers
            .iter()
            .any(|blocker| blocker.reason().contains("anchor_miss")),
        "the rendered reason names the metric: {blockers:?}"
    );
}

/// A false-reject rate above the policy bound blocks — the metric the
/// default flip most directly trades against.
#[test]
fn the_false_reject_rate_is_the_flip_gate() {
    let snapshot = U1Snapshot {
        anchor_only: SearchReplaceCounters {
            calls: 1_000,
            stale: 40,
            // 40 false rejects per 1,000 calls: 4%.
            false_reject: 40,
            ..SearchReplaceCounters::default()
        },
        token_bound: SearchReplaceCounters {
            calls: 1_000,
            ..SearchReplaceCounters::default()
        },
        precondition_required: 10,
        precondition_failed: 3,
    };
    let U1Verdict::Blocked(blockers) = evaluate(&snapshot) else {
        panic!("a 4% false-reject rate blocks the flip");
    };
    assert!(
        blockers.iter().any(|blocker| matches!(
            blocker,
            U1Blocker::MetricOverThreshold {
                metric: U1ThresholdMetric::FalseReject,
                ..
            }
        )),
        "the false-reject metric blocks: {blockers:?}"
    );
}

/// An all-green sample still never flips the default: the evaluator
/// reports the thresholds-met verdict (the flip is an explicit decision,
/// not an automatic consequence).
#[test]
fn an_all_green_sample_stays_awaiting_the_owner_ruling() {
    let snapshot = U1Snapshot {
        anchor_only: SearchReplaceCounters {
            calls: 1_000,
            anchor_miss: 5,
            ambiguity: 2,
            stale: 2,
            false_reject: 1,
        },
        token_bound: SearchReplaceCounters {
            calls: 1_000,
            stale: 20,
            false_reject: 15,
            ..SearchReplaceCounters::default()
        },
        precondition_required: 20,
        precondition_failed: 10,
    };
    let verdict = evaluate(&snapshot);
    assert_eq!(
        verdict,
        U1Verdict::ThresholdsMetAwaitingOwnerRuling,
        "green metrics still require the owner ruling before any default change"
    );
}

/// The threshold set itself is the policy surface: every gated metric is
/// covered, and the minimum sample is pinned.
#[test]
fn the_threshold_set_covers_the_d4_metrics() {
    let metrics: Vec<U1ThresholdMetric> = U1_THRESHOLDS.iter().map(|entry| entry.metric).collect();
    for required in [
        U1ThresholdMetric::AnchorMiss,
        U1ThresholdMetric::Ambiguity,
        U1ThresholdMetric::Stale,
        U1ThresholdMetric::FalseReject,
        U1ThresholdMetric::PreconditionRequired,
        U1ThresholdMetric::PreconditionFailed,
    ] {
        assert!(
            metrics.contains(&required),
            "the threshold set covers {required:?}: {metrics:?}"
        );
    }
    assert!(
        U1_THRESHOLDS.iter().all(|entry| match entry.metric {
            U1ThresholdMetric::AnchorMiss
            | U1ThresholdMetric::Ambiguity
            | U1ThresholdMetric::Stale
            | U1ThresholdMetric::FalseReject => entry.min_calls >= 100,
            // The totals are global counters, not per-call rates:
            // their gate is the ratio, with a non-zero-sample floor.
            U1ThresholdMetric::PreconditionRequired | U1ThresholdMetric::PreconditionFailed =>
                entry.min_calls >= 1,
        }),
        "every rate threshold carries a non-trivial minimum sample"
    );
    assert!(
        U1_THRESHOLDS
            .iter()
            .all(|entry| entry.rate_bound_per_mille <= 1_000),
        "rate bounds are per-mille and bounded by 1000"
    );
}

/// The counters read side is live: the capture reads the counters
/// in-process from existing instrumentation.
#[test]
fn the_u1_counters_are_readable() {
    let snapshot = capture_u1_snapshot();
    // The capture reads both classes plus both rejection counters.
    assert!(
        snapshot.anchor_only.calls == 0 && snapshot.token_bound.calls == 0,
        "this binary never drives search_replace, so the counters are zero: {snapshot:?}"
    );
    let _ = (snapshot.precondition_required, snapshot.precondition_failed);
}
