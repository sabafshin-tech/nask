// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Fmt result DTOs (`nask vault fmt` / the `vault_fmt` MCP tool).
//!
//! ONE mapping from the core fmt report ([`nask_core::fmt::FmtReport`])
//! to the wire shape both frontends serialize: the CLI's `--json` output
//! and the MCP tool's structured content, so the two faces cannot drift.

use serde::Serialize;

/// One refused file in a fmt run: the fix pass produced a result the
/// safety gates reject, so the file was left untouched.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FmtConflictResult {
    /// The vault-relative display path.
    pub path: String,
    /// Why the file was refused.
    pub reason: String,
}

/// One processed file in a fmt run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FmtFileResult {
    /// The vault-relative display path.
    pub path: String,
    /// Whether the fix pass changed the file's bytes.
    pub changed: bool,
    /// The rules that applied a fix, sorted; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed_rules: Vec<String>,
    /// Iterations the fix loop ran.
    pub iterations: usize,
    /// Whether the fix loop converged.
    pub converged: bool,
    /// Whether the fixed bytes were written.
    pub wrote: bool,
    /// The post-write version token, present only for written files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Result of a fmt run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct FmtResult {
    /// Every target visited (processed plus refused files).
    pub checked: usize,
    /// Files the fix pass would change (or changed).
    pub changed: usize,
    /// Files the fix pass left byte-identical.
    pub unchanged: usize,
    /// Files whose fixed bytes were written.
    pub written: usize,
    /// Whether the run was a check-mode preview; omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub check: bool,
    /// Refused files, in target order; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<FmtConflictResult>,
    /// Processed files, in target order.
    pub files: Vec<FmtFileResult>,
}

impl FmtResult {
    /// Map one core fmt report onto the shared wire shape. `check`
    /// distinguishes a preview from a write run (the report itself
    /// carries `written`, but an empty write run and a preview would
    /// otherwise be indistinguishable).
    #[must_use]
    pub fn from_report(report: &nask_core::fmt::FmtReport, check: bool) -> Self {
        Self {
            checked: report.checked,
            changed: report.changed,
            unchanged: report.unchanged,
            written: report.written,
            check,
            conflicts: report
                .conflicts
                .iter()
                .map(|conflict| FmtConflictResult {
                    path: conflict.path.clone(),
                    reason: conflict.reason.clone(),
                })
                .collect(),
            files: report
                .files
                .iter()
                .map(|file| FmtFileResult {
                    path: file.path.clone(),
                    changed: file.changed,
                    fixed_rules: file.fixed_rules.clone(),
                    iterations: file.iterations,
                    converged: file.converged,
                    wrote: file.wrote,
                    version: file.version.clone(),
                })
                .collect(),
        }
    }
}
