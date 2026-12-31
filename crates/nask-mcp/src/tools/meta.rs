// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Health/metadata tools (`vault_info`, `validate`, `reindex`,
//! `doctor_fix`, `vault_fmt`). `config` (read), `validate`, and
//! `vault_info` are always enabled; `reindex`, `doctor_fix`, and
//! `vault_fmt` are gated mutations
//! (derived state only, the shared doctor repair catalogue, and the
//! fix-based formatter, respectively). `ping` is absent by design:
//! initialize/`ping`-style health checks are protocol-level concerns
//! (the transport answers, or the session is not there), and no user
//! depends on it.
//!
//! The `validate` tool runs through the shared core seam
//! ([`nask_core::validate::validate_run`] — the same runner the CLI
//! `vault validate` command calls), with `paths` / `findings_only`
//! scoping arguments.
//!
//! `reindex` is the MCP face of `nask vault index rebuild`: the
//! explicit operator rebuild of the derived full-text index, reporting
//! the document count and elapsed time. `doctor_fix` is the MCP face of
//! `nask vault doctor fix`: the SAME shared run
//! ([`nask_core::doctor::doctor_run`]) the CLI renders, so the check and
//! repair catalogue cannot drift between transports.
//! `vault_fmt` is the MCP face of `nask vault fmt`: the SAME shared run
//! ([`nask_core::fmt::format_vault`]) the CLI renders, with `check`
//! defaulting to true so an exploratory call cannot rewrite the vault.
//! `vault_info` surfaces the index staleness classification and the same
//! actionable hint `nask vault doctor` prints (the shared
//! [`nask_core::reindex::reindex_hint`] text).

use nask_api::{DoctorResult, FmtResult, ReindexResult, ValidateResult, VaultInfoResult};
use nask_core::{
    doctor::{DoctorArea, DoctorOptions},
    fmt,
    validate::{ValidateOptions, validate_run},
};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;
use std::path::PathBuf;

use crate::NaskServer;

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = meta_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Vault overview: root path, doc and issue counts, the active
    /// embedded-block parser mode (`lint.blocks:` — `heuristic` or
    /// `strict`), and the archive's size, bound state, seals, and residue.
    #[tool(
        description = "Vault facts: root, counts, parser mode, index state, the effective workflow (status machine plus issue type map), and the archive block (size, bound state, seals, residue). Details: nask://guide/overview.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn vault_info(&self) -> Result<Json<VaultInfoResult>, crate::tools::ToolError> {
        // Every part of this report is blocking work — the config
        // accessor reads, the doc/issue count walks, the archive state
        // walk, and the index-freshness probe (a stat walk plus
        // `Index::open`) — so it runs on the blocking pool.
        let vault = self.vault.clone();
        let result = tokio::task::spawn_blocking(move || {
            let blocks_mode = vault
                .lint_blocks_mode()
                // The one-envelope rule holds for every tool.
                .map_err(|error| {
                    crate::tools::ToolError::rejection(format!("nask.yaml: {error}"))
                })?;
            let index_auto = vault.index_auto().map_err(|error| {
                crate::tools::ToolError::rejection(format!("nask.yaml: {error}"))
            })?;
            let workflow = nask_core::workflow::EffectiveWorkflow::derive(
                &vault.status_machine().map_err(|error| {
                    crate::tools::ToolError::rejection(format!("nask.yaml: {error}"))
                })?,
                &vault.type_machine().map_err(|error| {
                    crate::tools::ToolError::rejection(format!("nask.yaml: {error}"))
                })?,
            );
            let freshness = nask_core::reindex::freshness(&vault);
            let counts = nask_core::vault::vault_counts(&vault).map_err(|error| {
                crate::tools::ToolError::rejection(format!("vault info: {error}"))
            })?;
            let archive_config = vault.archive_config().map_err(|error| {
                crate::tools::ToolError::rejection(format!("nask.yaml: {error}"))
            })?;
            let archive_observability = nask_core::archive::archive_observability(
                &vault,
                &archive_config,
                counts.issue_count(),
            )
            .map_err(|error| crate::tools::ToolError::rejection(format!("vault info: {error}")))?;
            Ok::<_, crate::tools::ToolError>(VaultInfoResult {
                root: vault.root.display().to_string(),
                doc_count: counts.doc_count(),
                managed_doc_count: counts.managed_doc_count(),
                issue_count: counts.issue_count(),
                archive: nask_api::ArchiveInfo::from_observability(&vault, &archive_observability),
                blocks_mode: match blocks_mode {
                    nask_core::lint_block::BlockParserMode::Strict => "strict".to_string(),
                    nask_core::lint_block::BlockParserMode::Heuristic => "heuristic".to_string(),
                },
                index_auto,
                index_stale: freshness != nask_core::reindex::IndexFreshness::Fresh,
                index_hint: nask_core::reindex::reindex_hint(freshness).map(str::to_string),
                workflow,
            })
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("vault info", &join))??;
        Ok(Json(result))
    }

    /// Rebuild the full-text search index on demand.
    #[tool(
        description = "Rebuild the derived full-text index (forced, idempotent; only derived state is written); use it after bulk writes or on a stale warning. Details: nask://guide/search.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn reindex(&self) -> Result<Json<ReindexResult>, crate::tools::ToolError> {
        // The rebuild is blocking work (source walk + tantivy writer):
        // run it on the blocking pool, under the same per-vault index
        // lock the search-path refreshes use, so a reindex can never
        // race a concurrent rebuild of the same index directory.
        let _guard = self.index_lock.lock().await;
        let vault = self.vault.clone();
        let result = tokio::task::spawn_blocking(move || {
            let report =
                nask_core::reindex::reindex(&vault).map_err(crate::tools::ToolError::rejection)?;
            let skipped = report
                .skipped
                .iter()
                .map(|(path, _)| nask_core::graph::vault_relative_path(&vault, path))
                .collect();
            Ok::<_, crate::tools::ToolError>(ReindexResult {
                documents: report.documents,
                duration_ms: report.duration_ms,
                skipped,
            })
        })
        .await
        .map_err(|join| {
            crate::tools::ToolError::rejection(format!("reindex task failed: {join}"))
        })??;
        Ok(Json(result))
    }

    /// Validate the vault against the schema and lint it.
    #[tool(
        description = "Validate and lint docs and issues; paths scopes both phases, findings_only trims clean files, a whole-vault call summarises. Details: nask://guide/validation.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn validate(
        &self,
        Parameters(args): Parameters<ValidateArgs>,
    ) -> Result<Json<ValidateResult>, crate::tools::ToolError> {
        let paths: Vec<PathBuf> = args
            .paths
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let findings_only = args.findings_only.unwrap_or(false);
        let scoped = !paths.is_empty();
        // The whole-vault run reads every target plus the schema, lint
        // context, and graph — blocking work that must not sit on a
        // runtime thread: run it on the blocking pool.
        let vault = self.vault.clone();
        let run = tokio::task::spawn_blocking(move || {
            let options = ValidateOptions {
                paths: &paths,
                findings_only,
            };
            validate_run(&vault, &options)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("validate", &join))?
        .map_err(crate::tools::ToolError::rejection)?;
        // A scoped call is the uncapped canonical report; the unscoped
        // default is a summary plus a capped sample.
        Ok(Json(ValidateResult::from_run(run, scoped)))
    }

    /// Repair vault health: the same checks + repairs `nask vault doctor
    /// fix` runs, returned as the shared structured result.
    #[tool(
        description = "Repair vault health: doctor checks plus the selected repairs (workflow pin, tool names, layout, slugs, sections, templates, archive, managed, index). Details: nask://guide/validation.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn doctor_fix(
        &self,
        Parameters(args): Parameters<DoctorFixArgs>,
    ) -> Result<Json<DoctorResult>, crate::tools::ToolError> {
        let paths: Vec<PathBuf> = args
            .paths
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let requested = args.only.unwrap_or_default();
        let only: Vec<DoctorArea> = requested
            .iter()
            .filter_map(|name| DoctorArea::from_wire(name))
            .collect();
        // Unknown area names must fail loudly, never silently repair
        // nothing (the tools:/disabled_templates typo-guard convention).
        if only.len() != requested.len() {
            let valid: Vec<&str> = DoctorArea::ALL
                .iter()
                .map(|area| area.wire_name())
                .collect();
            return Err(crate::tools::ToolError::rejection(format!(
                "unknown repair area in only: valid areas are {}",
                valid.join(", ")
            )));
        }
        let dry_run = args.dry_run.unwrap_or(false);
        let skeleton_only = args.skeleton_only.unwrap_or(false);
        // The repair run writes content, config, and derived state: hold
        // the per-vault mutation lock across the whole cycle like every
        // other mutating tool.
        let _guard = self.mutation_lock.lock().await;
        let vault = self.vault.clone();
        let run = tokio::task::spawn_blocking(move || {
            let annotations = crate::tool_annotations_from_router(&Self::tool_router());
            let options = DoctorOptions {
                paths: &paths,
                only: &only,
                fix: true,
                dry_run,
                skeleton_only,
                annotations: &annotations,
            };
            nask_core::doctor::doctor_run(&vault, &options)
        })
        .await
        .map_err(|join| crate::tools::ToolError::rejection(format!("doctor task failed: {join}")))?
        .map_err(crate::tools::ToolError::rejection)?;
        Ok(Json(DoctorResult::from_run(&run)))
    }

    /// Format markdown files with the fix-based engine.
    #[tool(
        description = "Format markdown with the fix-based engine (markdown + rumdl rules); check: true previews without writing, protected ranges are refused. Details: nask://guide/validation.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn vault_fmt(
        &self,
        Parameters(args): Parameters<VaultFmtArgs>,
    ) -> Result<Json<FmtResult>, crate::tools::ToolError> {
        let paths: Vec<PathBuf> = args
            .paths
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let check = args.check.unwrap_or(true);
        let options = fmt::FmtOptions {
            check,
            rules: args.rules.unwrap_or_default(),
            no_exclude: args.no_exclude.unwrap_or(false),
            keep_text: false,
        };
        // The run rewrites fixed files: hold the per-vault mutation lock
        // across the whole cycle like every other mutating tool.
        let _guard = self.mutation_lock.lock().await;
        let vault = self.vault.clone();
        let report =
            tokio::task::spawn_blocking(move || fmt::format_vault(&vault, &paths, &options))
                .await
                .map_err(|join| {
                    crate::tools::ToolError::rejection(format!("fmt task failed: {join}"))
                })?
                .map_err(crate::tools::ToolError::rejection)?;
        Ok(Json(FmtResult::from_report(&report, check)))
    }
}

/// Arguments of the `validate` tool: optional scoping and
/// payload pruning over the shared core validate + lint run.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ValidateArgs {
    /// Files to validate and lint (a docs-tree, issues-tree or registered path, relative to the vault root; a directory recurses through its markdown files). Default: every doc and issue.
    #[serde(default)]
    paths: Option<Vec<String>>,
    /// Keep only files with lint findings or failing blocks (clean-file reports are omitted; the validated count is unchanged).
    #[serde(default)]
    findings_only: Option<bool>,
}

/// Arguments of the `doctor_fix` tool: the repair run's scope.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct DoctorFixArgs {
    /// Files to repair (paths under docs/ or issues/, relative to the vault root; a directory recurses). Paths select the document scope: only the sections area runs, and combining paths with a vault-level only area is rejected.
    #[serde(default)]
    paths: Option<Vec<String>>,
    /// Restrict the run to these repair areas (workflow, gating, layout, slugs, sections, templates, archive, managed, index). Omitted = every area.
    #[serde(default)]
    only: Option<Vec<String>>,
    /// Plan the repairs and report without writing anything.
    #[serde(default)]
    dry_run: Option<bool>,
    /// Strip template-verbatim placeholder prose from existing sections (destructive; explicit consent), in addition to the section backfill.
    #[serde(default)]
    skeleton_only: Option<bool>,
}

/// Arguments of the `vault_fmt` tool: the formatting scope and the
/// write opt-in.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct VaultFmtArgs {
    /// Files to format (paths under docs/ or issues/, relative to the vault root; a directory recurses). Default: every doc and issue.
    #[serde(default)]
    paths: Option<Vec<String>>,
    /// Report what would change without writing anything. Default: true — a write is an explicit opt-in (pass false).
    #[serde(default)]
    check: Option<bool>,
    /// Restrict the fix pass to these markdown rule ids (canonical ids or aliases; an unknown id is an error). Default: every active rule.
    #[serde(default)]
    rules: Option<Vec<String>>,
    /// Also format files matched by the vault .rumdl.toml exclude globs.
    #[serde(default)]
    no_exclude: Option<bool>,
}
