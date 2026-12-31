// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Archive result DTOs (`nask vault archive ...` and the `archive_hydrate`
//! tool).
//!
//! ONE mapping from the core archive reports ([`nask_core::archive`]) to
//! the wire shapes both frontends serialize: the CLI's `--json` output and
//! the MCP tool's structured content, so the two faces cannot drift.

use std::path::Path;

use nask_core::archive::{
    ArchiveInspectReport, ArchiveLineKind, ArchiveLogStats, ArchiveObservability,
    ArchiveVerifyReport, ArchivedRecordRow, HydrateReport,
};
use nask_core::graph::vault_relative_path;
use nask_core::vault::Vault;
use serde::Serialize;

/// `skip_serializing_if` helper: a zero ratio is the default.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires fn(&f64) -> bool"
)]
const fn is_zero_ratio(value: &f64) -> bool {
    value.to_bits() == 0
}

/// One issue materialized by `archive hydrate`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveHydratedIssue {
    /// The issue id.
    pub id: String,
    /// The vault-relative markdown file written (for a dry run: the path
    /// that would be written).
    pub path: String,
    /// The record's stored status (hydrate never changes it).
    pub status: String,
    /// The live file's read-back version token (its raw bytes, the token
    /// the unified read serves); omitted on a dry run (absent = empty).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
}

/// Result of `archive hydrate`: materialize archived records back to
/// markdown files, from the parsed record (slug, comments, history,
/// linked commits, and passthrough fields intact). The archive record is
/// kept — the live file shadows it ("markdown wins" on read).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveHydrateResult {
    /// Ids materialized, in requested order (for a dry run: the ids that
    /// would materialize).
    pub hydrated: Vec<ArchiveHydratedIssue>,
    /// Ids skipped because a live file already exists (`if_missing`);
    /// omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_live: Vec<String>,
    /// Whether this was a dry run (nothing written); omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub dry_run: bool,
}

impl ArchiveHydrateResult {
    /// Map a core hydrate report to the wire shape.
    #[must_use]
    pub fn from_report(vault: &Vault, report: &HydrateReport) -> Self {
        Self {
            hydrated: report
                .hydrated
                .iter()
                .map(|row| ArchiveHydratedIssue {
                    id: row.id.clone(),
                    path: vault_relative_path(vault, &row.path),
                    status: row.status.to_string(),
                    version: row.version.clone(),
                })
                .collect(),
            already_live: report.already_live.clone(),
            dry_run: report.dry_run,
        }
    }
}

/// One effective archived record row (`vault archive list`).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveListRow {
    /// The issue id.
    pub id: String,
    /// The record title.
    pub title: String,
    /// The record's stored status, as stored at archive time (never
    /// changed by hydration). A closed-log row arrives with the status
    /// the record held when it was archived: `closed` arrived by a close;
    /// any other stored status in a closed log is residue — archived under
    /// a status outside the current archive statuses, cleared by
    /// `vault archive hydrate` followed by a status transition. A
    /// trash-log row arrived by deletion and carries the status the issue
    /// held at deletion; recover it with `vault restore`.
    pub status: String,
    /// The record's project, when it has one; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The effective `updated_at` (the fold's).
    pub updated_at: String,
    /// The carrying archive log, vault-relative (a closed log or
    /// `trash.jsonl`).
    pub log: String,
    /// Snapshot lines for the id in the carrying log (including
    /// superseded ones); omitted when zero.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub snapshots: usize,
    /// Delta lines folded onto the id's last snapshot; omitted when zero.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub deltas: usize,
    /// Whether a live markdown file exists for the id (shadowed record);
    /// omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub shadowed: bool,
}

/// Result of `vault archive list` (rows mode).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveListResult {
    /// Rows matching the selection before pagination.
    pub total: usize,
    /// The returned page of rows, sorted by id.
    pub rows: Vec<ArchiveListRow>,
}

impl ArchiveListResult {
    /// Map a page of core rows to the wire shape.
    #[must_use]
    pub fn from_rows(vault: &Vault, rows: &[ArchivedRecordRow], total: usize) -> Self {
        Self {
            total,
            rows: rows
                .iter()
                .map(|row| ArchiveListRow {
                    id: row.id.clone(),
                    title: row.title.clone(),
                    status: row.status.to_string(),
                    project: row.project.clone(),
                    updated_at: row.updated_at.clone(),
                    log: vault_relative_path(vault, Path::new(&row.log)),
                    snapshots: row.snapshots,
                    deltas: row.deltas,
                    shadowed: row.shadowed,
                })
                .collect(),
        }
    }
}

/// Per-log statistics row (`vault archive list --summary` and `verify`).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveLogStatsResult {
    /// The vault-relative log path.
    pub path: String,
    /// Non-empty record lines.
    pub lines: usize,
    /// The log's byte size.
    pub bytes: u64,
    /// Distinct ids with an effective record.
    pub ids: usize,
    /// Legacy v2 snapshot lines (no `kind` key); omitted when zero.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub v2_snapshots: usize,
    /// v3 snapshot lines.
    pub snapshots: usize,
    /// Delta lines; omitted when zero.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub deltas: usize,
    /// Lines that do not parse; omitted when zero.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub invalid: usize,
    /// Effective records shadowed by a live markdown file; omitted when
    /// zero.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub shadowed: usize,
    /// `(deltas + superseded snapshots) / lines`; omitted when zero.
    #[serde(default, skip_serializing_if = "is_zero_ratio")]
    pub dirty_ratio: f64,
}

impl ArchiveLogStatsResult {
    /// Map one core stats row to the wire shape.
    #[must_use]
    pub fn from_stats(vault: &Vault, stats: &ArchiveLogStats) -> Self {
        Self {
            path: vault_relative_path(vault, Path::new(&stats.path)),
            lines: stats.lines,
            bytes: stats.bytes,
            ids: stats.ids,
            v2_snapshots: stats.v2_snapshots,
            snapshots: stats.snapshots,
            deltas: stats.deltas,
            invalid: stats.invalid,
            shadowed: stats.shadowed,
            dirty_ratio: stats.dirty_ratio,
        }
    }
}

/// One stored-status bucket of archived records.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveStatusCount {
    /// The record's stored status.
    pub status: String,
    /// Number of effective archived records carrying the status.
    pub records: usize,
}

/// One sealed segment's size against the rotation bound.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveSegmentInfo {
    /// The segment path, vault-relative.
    pub path: String,
    /// The segment's byte size.
    pub bytes: u64,
    /// Whether the segment exceeds the archive's rotation bound.
    pub over_bound: bool,
}

/// One closed log's size and bound state.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveLogInfo {
    /// The log's current append target, vault-relative.
    pub current: String,
    /// Bytes in the current file (`0` when absent).
    pub current_bytes: u64,
    /// Total bytes across the current file and its sealed segments.
    pub bytes: u64,
    /// Sealed segments, in fold order.
    pub segments: Vec<ArchiveSegmentInfo>,
    /// Whether any file of the log exceeds the rotation bound.
    pub over_bound: bool,
    /// Records in this log whose stored status is outside
    /// `archive.archive_statuses`.
    pub residue: usize,
}

/// The closed archive's size-and-bound block: markdown issue count,
/// archived records by stored status, per-log and per-segment sizes
/// against the rotation bound, rotation state, seal count, and residue.
/// Trash logs are outside the block — the bound and residue describe the
/// closed archive only.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveInfo {
    /// Markdown issue files under the issues tree (the live working set).
    pub markdown_issues: usize,
    /// Effective archived records across the closed logs (trash records
    /// are not counted).
    pub records: usize,
    /// Effective closed-archive records by stored status, sorted by
    /// status.
    pub records_by_status: Vec<ArchiveStatusCount>,
    /// The rotation bound in bytes (`archive.segment.max_bytes`); `0`
    /// means rotation is disabled.
    pub bound_bytes: u64,
    /// Whether rotation is enabled (`bound_bytes > 0`).
    pub rotation_enabled: bool,
    /// Sealed segment files across every closed log.
    pub seal_count: usize,
    /// Closed-archive records whose stored status is outside
    /// `archive.archive_statuses`.
    pub residue_count: usize,
    /// The stored statuses the residue records carry, sorted; omitted
    /// when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub residue_statuses: Vec<String>,
    /// One row per closed log, in discovery order.
    pub logs: Vec<ArchiveLogInfo>,
}

impl ArchiveInfo {
    /// Map the core observability block to the wire shape.
    #[must_use]
    pub fn from_observability(vault: &Vault, observability: &ArchiveObservability) -> Self {
        Self {
            markdown_issues: observability.markdown_issues,
            records: observability.records,
            records_by_status: observability
                .records_by_status
                .iter()
                .map(|(status, records)| ArchiveStatusCount {
                    status: status.to_string(),
                    records: *records,
                })
                .collect(),
            bound_bytes: observability.bound_bytes,
            rotation_enabled: observability.rotation_enabled,
            seal_count: observability.seal_count,
            residue_count: observability.residue_count,
            residue_statuses: observability
                .residue_statuses
                .iter()
                .map(ToString::to_string)
                .collect(),
            logs: observability
                .logs
                .iter()
                .map(|log| ArchiveLogInfo {
                    current: vault_relative_path(vault, &log.current),
                    current_bytes: log.current_bytes,
                    bytes: log.bytes,
                    over_bound: log.over_bound,
                    residue: log.residue,
                    segments: log
                        .segments
                        .iter()
                        .map(|segment| ArchiveSegmentInfo {
                            path: vault_relative_path(vault, &segment.path),
                            bytes: segment.bytes,
                            over_bound: segment.over_bound,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// Result of `vault archive list --summary`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveSummaryResult {
    /// One row per archive file in the selected scope.
    pub logs: Vec<ArchiveLogStatsResult>,
    /// The closed archive's size-and-bound block: per-status counts,
    /// per-log and per-segment sizes against the bound, rotation state,
    /// seal count, and residue.
    pub archive: ArchiveInfo,
}

impl ArchiveSummaryResult {
    /// Map core stats rows and the observability block to the wire shape.
    #[must_use]
    pub fn from_report(
        vault: &Vault,
        stats: &[ArchiveLogStats],
        observability: &ArchiveObservability,
    ) -> Self {
        Self {
            logs: stats
                .iter()
                .map(|row| ArchiveLogStatsResult::from_stats(vault, row))
                .collect(),
            archive: ArchiveInfo::from_observability(vault, observability),
        }
    }
}

/// One archive line in an `inspect` report.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveRecordLineResult {
    /// The carrying log, vault-relative.
    pub log: String,
    /// 1-based line number in the log.
    pub line: usize,
    /// The record generation: `v2_snapshot`, `snapshot`, or `delta`.
    pub kind: String,
    /// Delta timestamp (absent for snapshots).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Delta action name (absent for snapshots).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Whether the stored content hash matches the canonical line;
    /// absent when the line carries no marker (legacy v2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash_ok: Option<bool>,
}

/// Result of `vault archive inspect`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveInspectResult {
    /// The issue id.
    pub id: String,
    /// Every archive line for the id (closed logs first, then trash).
    pub lines: Vec<ArchiveRecordLineResult>,
    /// The effective record's canonical snapshot-line digest.
    pub digest: String,
    /// Whether a live markdown file shadows the record; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub shadowed: bool,
    /// The vault-relative live markdown path when shadowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_path: Option<String>,
    /// The linked commits captured on the effective record; omitted when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_commits: Vec<nask_core::git_links::LinkedCommit>,
}

impl ArchiveInspectResult {
    /// Map a core inspect report to the wire shape.
    #[must_use]
    pub fn from_report(vault: &Vault, report: &ArchiveInspectReport) -> Self {
        Self {
            id: report.id.clone(),
            lines: report
                .lines
                .iter()
                .map(|line| ArchiveRecordLineResult {
                    log: vault_relative_path(vault, Path::new(&line.log)),
                    line: line.line,
                    kind: match line.kind {
                        ArchiveLineKind::V2Snapshot => "v2_snapshot",
                        ArchiveLineKind::Snapshot => "snapshot",
                        ArchiveLineKind::Delta => "delta",
                    }
                    .to_string(),
                    at: line.at.clone(),
                    action: line.action.clone(),
                    hash_ok: line.hash_ok,
                })
                .collect(),
            digest: report.digest.clone(),
            shadowed: report.shadowed,
            live_path: report
                .live_path
                .as_ref()
                .map(|path| vault_relative_path(vault, path)),
            linked_commits: report.linked_commits.clone(),
        }
    }
}

/// One finding row of `vault archive verify`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveVerifyFindingResult {
    /// The carrying log, vault-relative.
    pub log: String,
    /// 1-based line number.
    pub line: usize,
    /// The finding class: `invalid_record`, `bad_kind`, `orphan_delta`, or
    /// `hash_mismatch`.
    pub kind: String,
    /// The record id, when the line parsed far enough to know one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Human-readable detail.
    pub detail: String,
}

/// Result of `vault archive verify`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ArchiveVerifyResult {
    /// Per-log statistics.
    pub logs: Vec<ArchiveLogStatsResult>,
    /// Corruption-class findings in log/line order; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ArchiveVerifyFindingResult>,
    /// Ids carrying more than one snapshot (informational); omitted when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_ids: Vec<String>,
    /// Ids present in both a closed and a trash log (informational);
    /// omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cross_log_ids: Vec<String>,
}

impl ArchiveVerifyResult {
    /// Map a core verify report to the wire shape.
    #[must_use]
    pub fn from_report(vault: &Vault, report: &ArchiveVerifyReport) -> Self {
        Self {
            logs: report
                .logs
                .iter()
                .map(|row| ArchiveLogStatsResult::from_stats(vault, row))
                .collect(),
            findings: report
                .findings
                .iter()
                .map(|finding| ArchiveVerifyFindingResult {
                    log: vault_relative_path(vault, Path::new(&finding.log)),
                    line: finding.line,
                    kind: match finding.kind {
                        nask_core::archive::ArchiveVerifyFindingKind::InvalidRecord => {
                            "invalid_record"
                        }
                        nask_core::archive::ArchiveVerifyFindingKind::BadKind => "bad_kind",
                        nask_core::archive::ArchiveVerifyFindingKind::OrphanDelta => "orphan_delta",
                        nask_core::archive::ArchiveVerifyFindingKind::HashMismatch => {
                            "hash_mismatch"
                        }
                    }
                    .to_string(),
                    id: finding.id.clone(),
                    detail: finding.detail.clone(),
                })
                .collect(),
            duplicate_ids: report.duplicate_ids.clone(),
            cross_log_ids: report.cross_log_ids.clone(),
        }
    }
}
