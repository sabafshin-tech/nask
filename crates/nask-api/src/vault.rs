// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Vault-level result DTOs (`vault_info` / `nask vault-info`).

use serde::Serialize;

use crate::archive::ArchiveInfo;

/// Result of `vault_info`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct VaultInfoResult {
    /// Absolute path of the vault root.
    pub root: String,
    /// Document count: Markdown files under `docs/` plus every resolvable
    /// entry declared in the `managed_paths:` register.
    pub doc_count: usize,
    /// The `managed_paths:` breakdown of [`Self::doc_count`]: resolvable
    /// entries declared in the register. "Managed" here means declared in
    /// `managed_paths:`, not every document the vault knows about; a stale
    /// entry is a finding, never counted.
    pub managed_doc_count: usize,
    /// Markdown files under `issues/`.
    pub issue_count: usize,
    /// The closed archive's size-and-bound block: markdown issue count,
    /// archived records by stored status, per-log and per-segment sizes
    /// against the rotation bound, rotation state, seal count, and
    /// residue — the log set, bound, and residue read from the same state
    /// predicate `vault doctor` reports and repairs from.
    pub archive: ArchiveInfo,
    /// The active embedded-block parser mode (`lint.blocks:` in
    /// nask.yaml): `heuristic` (default) or `strict`.
    pub blocks_mode: String,
    /// The auto-indexing toggle (`index.auto:` in nask.yaml): when true
    /// (default) the full-text index is refreshed before searches; when
    /// false, searches use the last built index (stale with a warning)
    /// and `nask vault index rebuild` (or `nask vault doctor fix`)
    /// rebuilds explicitly.
    pub index_auto: bool,
    /// Whether the full-text index is missing or stale relative to its
    /// sources.
    pub index_stale: bool,
    /// The actionable rebuild hint when `index_stale` is true (the exact
    /// line `doctor` prints, naming `nask vault index rebuild`); omitted
    /// when fresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_hint: Option<String>,
    /// The effective workflow of this vault: the status machine (its
    /// statuses, transitions, exit rules, close sources, and escape
    /// hatches) plus the issue type map. Derived from the same source
    /// the generated guide tables render, so the served data cannot
    /// drift from the machine the tools enforce.
    pub workflow: nask_core::workflow::EffectiveWorkflow,
}

/// Result of `reindex`: the explicit operator rebuild of
/// the derived full-text index.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ReindexResult {
    /// Documents in the rebuilt index.
    pub documents: u64,
    /// Elapsed rebuild time in milliseconds.
    pub duration_ms: u64,
    /// Vault-relative paths of the source files skipped because they did
    /// not parse (the index is still rebuilt; results may be incomplete);
    /// omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}
