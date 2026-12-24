// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Doctor result DTOs (`vault doctor` / `vault doctor fix` / the
//! `doctor_fix` MCP tool).
//!
//! ONE mapping from the core run ([`nask_core::doctor::DoctorRun`]) to
//! the wire shape both frontends serialize: the CLI's `--json` output
//! and the MCP tool's structured content, so the two faces cannot drift.

use serde::Serialize;

use nask_core::doctor::{DoctorEventKind, DoctorRun};

/// One doctor check in the result.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorCheckDto {
    /// Stable check identifier (`workflow`, `gating`, `layout`,
    /// `conformance`, `templates`, `archive`, `managed`, `index`, or a
    /// cross-cutting check id such as `parse` / `schema-docs`).
    pub id: String,
    /// `ok` when the check found nothing, `finding` otherwise.
    pub status: String,
    /// The human detail: the ok line, or every finding row joined.
    pub detail: String,
    /// Whether a fix run over the selected areas repairs every finding
    /// this check reported (a dry run projects on this flag); omitted
    /// when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub fixable: bool,
}

/// One doctor repair action (ran, or — under `--dry-run` — planned).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorRepairDto {
    /// The repair area (`workflow`, `gating`, `layout`, `slugs`,
    /// `sections`, `templates`, `archive`, `managed`, `index`) or
    /// `hygiene` for the cross-cutting ignore-file reconciliations.
    pub area: String,
    /// The human action line.
    pub action: String,
}

/// Result of a doctor run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DoctorResult {
    /// Whether no findings remain (a fix run's residual state, a diagnose
    /// run's current state, or a dry run's projection).
    pub healthy: bool,
    /// Every check outcome, in execution order.
    pub checks: Vec<DoctorCheckDto>,
    /// Every repair that ran (or would run); omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repairs: Vec<DoctorRepairDto>,
}

impl DoctorResult {
    /// Map one core doctor run onto the shared wire shape.
    #[must_use]
    pub fn from_run(run: &DoctorRun) -> Self {
        let mut checks = Vec::new();
        let mut repairs = Vec::new();
        for event in &run.events {
            match event.kind {
                DoctorEventKind::Check { healthy, fixable } => checks.push(DoctorCheckDto {
                    id: event.id.clone(),
                    status: if healthy { "ok" } else { "finding" }.to_string(),
                    detail: event.lines.join("; "),
                    fixable,
                }),
                DoctorEventKind::Repair => repairs.push(DoctorRepairDto {
                    area: event.area.map_or_else(
                        || "hygiene".to_string(),
                        |area| area.wire_name().to_string(),
                    ),
                    action: event.lines.join("; "),
                }),
            }
        }
        Self {
            healthy: run.healthy,
            checks,
            repairs,
        }
    }
}
