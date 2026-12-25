// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Config-surface tools.
//!
//! Two tools, deliberately: `config` is READ-ONLY (its actions compose
//! the shared core registry readers) and `config_set` is the mutation
//! (validate-the-result, lossless patch, version-token CAS). A folded
//! one-tool shape would either mislabel reads or hide the read surface
//! behind a write gate; two tools keep reads alive under `preset: safe`
//! and let a client deny writes without losing the guide/read surface.
//! `config` read is on the always-enabled floor: a gating edit can
//! always be inspected and repaired from the tool surface.

use nask_api::{
    ConfigCheckResult, ConfigEffectiveResult, ConfigGetResult, ConfigListResult, ConfigSetResult,
    ConfigWhereResult,
};
use nask_core::{config as config_core, config_edit};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::NaskServer;

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = config_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Inspect configuration: list every key, read one, resolve the
    /// effective view, discover paths, or validate the file.
    #[tool(
        description = "List or inspect the vault configuration (.nask/nask.yaml): registry keys with values and sources, one key in full, the effective view, discovery facts and env overrides, or a loader check. Details: nask://config/overview.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn config(
        &self,
        Parameters(args): Parameters<ConfigArgs>,
    ) -> Result<Json<serde_json::Value>, crate::tools::ToolError> {
        // The read actions compose config-file reads (every action) plus
        // the gating-annotation build (`effective`/`check`) — blocking
        // work on the blocking pool.
        let annotations = crate::tool_annotations_from_router(&self.tool_router);
        let vault = self.vault.clone();
        let result = tokio::task::spawn_blocking(
            move || -> Result<serde_json::Value, crate::tools::ToolError> {
                let action = args.action.as_str();
                let value = match args.action {
                    ConfigAction::List => {
                        let list = config_core::list(&vault)
                            .map_err(crate::tools::ToolError::rejection)?;
                        let mut result = ConfigListResult::from_list(&vault, &list);
                        if args.file_only.unwrap_or(false) {
                            result.entries.retain(|entry| entry.present);
                        }
                        serde_json::to_value(&result)
                    }
                    ConfigAction::Get => {
                        let key = args.key.as_deref().ok_or_else(|| {
                            crate::tools::ToolError::rejection("config get requires key")
                        })?;
                        let view = config_core::get(&vault, key)
                            .map_err(crate::tools::ToolError::rejection)?;
                        serde_json::to_value(ConfigGetResult::from(&view))
                    }
                    ConfigAction::Effective => {
                        let effective = config_core::effective(
                            &vault,
                            &annotations,
                            nask_api::gating::ALWAYS_ENABLED,
                        )
                        .map_err(crate::tools::ToolError::rejection)?;
                        serde_json::to_value(ConfigEffectiveResult::from(&effective))
                    }
                    ConfigAction::Where => {
                        let where_is = config_core::where_is(&vault)
                            .map_err(crate::tools::ToolError::rejection)?;
                        serde_json::to_value(ConfigWhereResult::from_view(&vault, &where_is))
                    }
                    ConfigAction::Check => {
                        let check = config_core::check(&vault, &annotations)
                            .map_err(crate::tools::ToolError::rejection)?;
                        serde_json::to_value(ConfigCheckResult::from_check(&vault, &check))
                    }
                }
                .map_err(crate::tools::ToolError::rejection)?;
                let mut object = value.as_object().cloned().unwrap_or_default();
                object.insert(
                    "action".to_string(),
                    serde_json::Value::String(action.to_string()),
                );
                Ok(serde_json::Value::Object(object))
            },
        )
        .await
        .map_err(|join| crate::tools::blocking_join_error("config", &join))??;
        Ok(Json(result))
    }

    /// Change configuration: set/unset a scalar key or add/remove a list
    /// item, with validate-the-result, a lossless YAML patch, an atomic
    /// write, and a version-token CAS.
    #[tool(
        description = "Set the vault configuration (.nask/nask.yaml): set, unset, add, or remove a key — validated, lossless, atomic, token-mandatory; structured blocks are refused. Details: nask://config/overview.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn config_set(
        &self,
        Parameters(args): Parameters<ConfigSetArgs>,
    ) -> Result<Json<ConfigSetResult>, crate::tools::ToolError> {
        // The config write is a file read-modify-write: hold the
        // per-vault mutation lock across the cycle like every other
        // mutating tool, so concurrent calls serialize in-process — an
        // in-process waiter queues on this lock instead of occupying a
        // worker behind the cross-process flock inside
        // `config_edit::apply` (which still guards CLI-vs-MCP races).
        let _guard = self.mutation_lock.lock().await;
        let op = args.op.unwrap_or(ConfigSetOpArg::Set).into();
        let written = config_edit::apply(
            &self.vault,
            op,
            &args.key,
            args.value.as_deref(),
            args.expect_version.as_deref().unwrap_or(""),
            args.dry_run.unwrap_or(false),
            &crate::tool_annotations_from_router(&self.tool_router),
        )
        .map_err(crate::tools::ToolError::rejection)?;
        Ok(Json(ConfigSetResult::from_write(&self.vault, &written)))
    }
}

/// Arguments of the `config` read tool.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ConfigArgs {
    /// The action: list | get | effective | where | check.
    action: ConfigAction,
    /// The dotted key for get, e.g. index.auto.
    #[serde(default)]
    key: Option<String>,
    /// list: keep only keys present in the config file.
    #[serde(default)]
    file_only: Option<bool>,
}

/// The config tool's action enum.
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ConfigAction {
    /// Every registry key with its resolved value and source.
    List,
    /// One key with its value, default, source, and verdict.
    Get,
    /// The loader-resolved runtime view.
    Effective,
    /// Discovery facts and env overrides.
    Where,
    /// Run every loader against the file (never writes).
    Check,
}

impl ConfigAction {
    /// The stable wire label.
    const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Get => "get",
            Self::Effective => "effective",
            Self::Where => "where",
            Self::Check => "check",
        }
    }
}

/// Arguments of the `config_set` mutation tool.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ConfigSetArgs {
    /// The dotted key, e.g. index.auto.
    key: String,
    /// The value (YAML scalar semantics) or the list item.
    #[serde(default)]
    value: Option<String>,
    /// The op: set (default) | unset | add | remove.
    #[serde(default)]
    op: Option<ConfigSetOpArg>,
    /// Validate and report without writing.
    #[serde(default)]
    dry_run: Option<bool>,
    /// Expect-version token for the config file's current bytes (the write class is MANDATORY; a stale token rejects loudly with the current one). The wire field is OPTIONAL so an omitted token reaches the typed precondition_required envelope, never a deserialize transport error.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    expect_version: Option<String>,
}

/// The config_set op enum.
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
enum ConfigSetOpArg {
    /// Set/replace a scalar value.
    Set,
    /// Remove a key (defaults resume).
    Unset,
    /// Append one item to a list-managed key.
    Add,
    /// Remove one item from a list-managed key.
    Remove,
}

impl From<ConfigSetOpArg> for config_edit::ConfigOp {
    fn from(op: ConfigSetOpArg) -> Self {
        match op {
            ConfigSetOpArg::Set => Self::Set,
            ConfigSetOpArg::Unset => Self::Unset,
            ConfigSetOpArg::Add => Self::Add,
            ConfigSetOpArg::Remove => Self::Remove,
        }
    }
}

#[cfg(test)]
mod mutation_lock_tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]
    use super::*;
    use nask_core::vault::Vault;
    use std::time::Duration;

    /// The per-vault mutation lock gates every file read-modify-write,
    /// `config_set` included: while the lock is held, a spawned
    /// `config_set` must park on it and not complete. Without the lock
    /// the handler runs through its own read-modify-write immediately
    /// (its only serialization is the cross-process flock, which nothing
    /// else holds here), so it finishes inside the observation window —
    /// the worker-occupancy gap this test pins.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn config_set_parks_on_the_mutation_lock() -> anyhow::Result<()> {
        let root = nask_core::test_support::scratch_path(format!(
            "nask-mcp-config-lock-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let server =
            crate::NaskServer::with_vault(Vault::init(&root, "TEST")?).expect("server with vault");

        // The current config token, so the call succeeds once it runs.
        let version = nask_core::config::list(&server.vault)
            .expect("config list")
            .version;

        // Hold the per-vault mutation lock for the observation window.
        let guard = server.mutation_lock.lock().await;
        let server_for_set = server.clone();
        let handle = tokio::spawn(async move {
            server_for_set
                .config_set(Parameters(ConfigSetArgs {
                    key: "index.auto".to_string(),
                    value: Some("false".to_string()),
                    op: None,
                    dry_run: Some(true),
                    expect_version: Some(version),
                }))
                .await
        });

        // While the lock is held the handler must stay parked; the moment
        // it completes, it bypassed the lock.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while tokio::time::Instant::now() < deadline {
            assert!(
                !handle.is_finished(),
                "config_set completed while the per-vault mutation lock was held — \
                 it must acquire the lock like every other mutating handler"
            );
            tokio::task::yield_now().await;
        }

        // Release the lock: the handler proceeds and the call succeeds.
        drop(guard);
        let outcome = handle.await.expect("config set task joins");
        assert!(
            outcome.is_ok(),
            "config_set must succeed after the lock is released: {:?}",
            outcome.as_ref().err()
        );

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
