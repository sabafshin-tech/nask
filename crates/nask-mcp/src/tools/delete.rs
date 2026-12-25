// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Delete/restore tools: the unified soft-delete +
//! trash/restore surface for docs and issues.
//!
//! `delete` resolves a live target (doc or issue) and soft-deletes it —
//! a doc moves to `<docs>/.trash/`, an issue compacts to
//! `issues/.archive/trash.jsonl` (full-snapshot trash; the delta
//! machinery skips trash logs via `is_trash_log`). `restore` brings a
//! trashed entity back — a doc is moved back to `docs/`, an issue is
//! rehydrated from its trash record (which is then pruned from the log).
//! Both carry the acknowledged `delete`/`restore` semantics: the trash
//! round-trip is lossless, so delete is recoverable and restore is the
//! undo. The `version` token on `delete` is mandatory.

use nask_api::DeleteRestoreResult;
use nask_core::{doc, issue, target};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::NaskServer;

// The `#[tool]`/`#[tool_router]` macros generate a public surface that
// cannot carry rustdoc; the MCP-facing doc surface is the
// `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = delete_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Soft-delete a doc or issue into its trash (recoverable via
    /// `restore`).
    #[tool(
        description = "Soft-delete a doc or issue into trash — recoverable and lossless via restore; token-mandatory, other target kinds reject. Details: nask://guide/editing.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn delete(
        &self,
        Parameters(args): Parameters<DeleteArgs>,
    ) -> Result<Json<DeleteRestoreResult>, crate::tools::ToolError> {
        // The mutation lock serializes the whole delete RMW against other
        // writers (delete_checked already takes the per-target lock; the
        // vault lock keeps different-target deletes ordered too).
        let _guard = self.mutation_lock.lock().await;
        // The register entry owns the file's identity and the trash cannot
        // carry it: a reference that resolves to a register entry is refused
        // by name, and a reference that resolves to nothing but names a
        // register key is refused the same way. A reference another
        // resolver serves is never shadowed by the register.
        let resolved = match target::resolve(&self.vault, &args.target) {
            Ok(resolved) => resolved,
            Err(error) => {
                if target::registered_reference(&self.vault, &args.target) {
                    return Err(crate::tools::ToolError::rejection(format!(
                        "delete does not apply to a registered file: {} is declared in \
                         managed_paths in nask.yaml",
                        args.target
                    )));
                }
                return Err(crate::tools::ToolError::rejection(error));
            }
        };
        if resolved.protection_context(&self.vault).is_registered() {
            return Err(crate::tools::ToolError::rejection(format!(
                "delete does not apply to a registered file: {} is declared in managed_paths \
                 in nask.yaml",
                args.target
            )));
        }
        let (id, kind, location) = match &resolved {
            target::Target::ImportedDoc { id, .. } => {
                let destination = doc::delete_doc_checked(
                    &self.vault,
                    &args.target,
                    args.expect_version.as_deref().unwrap_or(""),
                )
                .map_err(crate::tools::ToolError::rejection)?;
                (
                    id.clone().unwrap_or_else(|| args.target.clone()),
                    "doc".to_string(),
                    nask_core::graph::vault_relative_path(&self.vault, &destination),
                )
            }
            target::Target::LiveIssue { id, .. } => {
                let destination = issue::delete_issue_checked(
                    &self.vault,
                    &args.target,
                    args.expect_version.as_deref().unwrap_or(""),
                )
                .map_err(crate::tools::ToolError::rejection)?;
                (
                    id.clone(),
                    "issue".to_string(),
                    nask_core::graph::vault_relative_path(&self.vault, &destination),
                )
            }
            other => {
                return Err(crate::tools::ToolError::rejection(format!(
                    "delete does not apply to a {} target: only docs and issues can be soft-deleted",
                    other.kind().wire_name()
                )));
            }
        };
        Ok(Json(DeleteRestoreResult {
            id,
            kind,
            action: "delete".to_string(),
            location,
        }))
    }

    /// Restore a trashed doc or issue (the undo of `delete`).
    #[tool(
        description = "Restore a trashed doc or issue losslessly; takes no token (it reverses a tokened delete), trashed ids only. Details: nask://guide/editing.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn restore(
        &self,
        Parameters(args): Parameters<RestoreArgs>,
    ) -> Result<Json<DeleteRestoreResult>, crate::tools::ToolError> {
        let _guard = self.mutation_lock.lock().await;
        // Doc restoration first (primary address: frontmatter id or stem).
        match doc::restore_doc(&self.vault, &args.target) {
            Ok(path) => {
                let id = doc::read_doc(&self.vault, &path.display().to_string())
                    .ok()
                    .and_then(|d| d.field_str("id"))
                    .unwrap_or_else(|| args.target.clone());
                return Ok(Json(DeleteRestoreResult {
                    id,
                    kind: "doc".to_string(),
                    action: "restore".to_string(),
                    location: nask_core::graph::vault_relative_path(&self.vault, &path),
                }));
            }
            // Both a doc-side miss and a doc-side register clause leave the
            // issue stage open: a register key has no trash record, yet the
            // same raw reference may name a trashed issue, so the register
            // clause is a doc-side miss for the combined restore rather
            // than a verdict on it.
            Err(doc_err @ (doc::DocError::NotFound(_) | doc::DocError::Registered { .. })) => {
                // The doc side WAS searched and its error carries the
                // resolution info (trashed candidates / ambiguity / the
                // register clause). Keep it through the fall-through: the
                // combined rejection must say what the doc side found
                // before defaulting to the issue-side wording.
                match issue::restore_issue(&self.vault, &args.target) {
                    Ok(path) => {
                        let id = issue::read_issue(&self.vault, &args.target)
                            .map_or_else(|_| args.target.clone(), |i| i.id);
                        Ok(Json(DeleteRestoreResult {
                            id,
                            kind: "issue".to_string(),
                            action: "restore".to_string(),
                            location: nask_core::graph::vault_relative_path(&self.vault, &path),
                        }))
                    }
                    // A register clause from the issue stage is that stage's
                    // own conversion of its miss, not a second answer: both
                    // stages were consulted.
                    Err(issue::IssueError::NotFound(_) | issue::IssueError::Registered { .. }) => {
                        if matches!(doc_err, doc::DocError::Registered { .. }) {
                            return Err(crate::tools::ToolError::rejection(doc_err));
                        }
                        Err(crate::tools::ToolError::rejection(format!(
                            "no trashed doc or issue matches {:?}; doc-side: {doc_err}",
                            args.target
                        )))
                    }
                    Err(error) => Err(crate::tools::ToolError::rejection(error)),
                }
            }
            Err(error) => return Err(crate::tools::ToolError::rejection(error)),
        }
    }
}

/// Arguments for `delete` (mirrors `nask delete`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteArgs {
    /// Target reference: a doc id / file stem / documented path, or an issue id (the same resolution as the read tool). Only live docs and issues can be deleted.
    pub target: String,
    /// The target's expect-version token: a stale token rejects loudly. The wire field is OPTIONAL so an omitted token reaches the typed precondition_required envelope (never a deserialize transport error); a token from any read surface is accepted — the write boundary compares it against the current bytes.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub expect_version: Option<String>,
}

/// Arguments for `restore` (mirrors `nask restore`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreArgs {
    /// Target reference: the id (or, for a doc, the original stem) of the trashed doc or issue.
    pub target: String,
}
