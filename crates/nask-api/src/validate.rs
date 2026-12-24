// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Whole-vault validation result DTO (`validate` / `nask lint` findings).

use serde::Serialize;

/// The unscoped default's sample cap: a call without `paths` returns at
/// most this many file reports (`findings_count`/`findings_truncated`
/// describe the whole set). The scoped call is the canonical uncapped
/// report.
pub const SAMPLE_CAP: usize = 20;

/// Result of `validate`.
///
/// Stable result shape: `validated` and `violations`
/// keep their meaning; the new `findings` field carries the full lint
/// reports (markdown rules + embedded block validation + nask-native
/// checks) — the same data `nask lint` prints.
///
/// Payload sizing: a call that names `paths` is the uncapped
/// canonical report; the unscoped default is a summary — the whole-set
/// `findings_count` (files with findings) plus at most [`SAMPLE_CAP`]
/// non-clean file reports, with `findings_truncated` as the marker.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ValidateResult {
    /// Number of documents checked.
    pub validated: usize,
    /// Per-file violations; omitted when empty (a clean vault).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
    /// Per-file lint reports (findings + block validation); omitted when
    /// empty (a clean vault).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<nask_core::lint::FileReport>,
    /// The whole set's count of files with findings or failing blocks,
    /// before the unscoped sample cap; omitted when zero (scoped calls
    /// omit it: `findings` is the whole set there).
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub findings_count: usize,
    /// Whether the unscoped default capped `findings`; omitted when false
    /// (and always on scoped calls).
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub findings_truncated: bool,
}

impl ValidateResult {
    /// Shape one run for the response: `scoped` is true when the caller
    /// named `paths` — the uncapped canonical report. The
    /// unscoped default samples the non-clean reports at [`SAMPLE_CAP`]
    /// and states the whole-set count with the truncation marker.
    #[must_use]
    pub fn from_run(run: nask_core::validate::ValidateRun, scoped: bool) -> Self {
        let with_findings = run
            .findings
            .iter()
            .filter(|report| !report.is_clean())
            .count();
        if scoped {
            return Self {
                validated: run.validated,
                violations: run.violations,
                findings: run.findings,
                findings_count: 0,
                findings_truncated: false,
            };
        }
        let sample: Vec<nask_core::lint::FileReport> = run
            .findings
            .into_iter()
            .filter(|report| !report.is_clean())
            .take(SAMPLE_CAP)
            .collect();
        Self {
            validated: run.validated,
            violations: run.violations,
            findings_truncated: with_findings > sample.len(),
            findings: sample,
            findings_count: with_findings,
        }
    }
}
