// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! MCP prompts (user-invoked templates): `vault_guide`, `new_adr`,
//! `triage_issue`.

use nask_core::resources;
use rmcp::{
    ErrorData as McpError,
    handler::server::wrapper::Parameters,
    model::{GetPromptResult, PromptMessage, Role},
    prompt, prompt_router, schemars,
};
use serde::Deserialize;
use serde_json::json;

use nask_core::{issue, vault::Vault};

use crate::{NaskServer, list_issues_on_disk};

// ---------------------------------------------------------------------------
// Prompt handlers
// ---------------------------------------------------------------------------

/// Arguments for the `new_adr` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct NewAdrArgs {
    /// The ADR title.
    pub title: String,
    /// ADR status (default `proposed`).
    #[serde(default)]
    pub status: Option<String>,
}

/// Arguments for the `triage_issue` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct TriageArgs {
    /// Issue id, or a case-insensitive title substring.
    pub issue_id: String,
}

/// Prompt handlers: one MCP prompt per method, wired by rmcp. The
/// generated pub surface is documented via `#[prompt(description = ...)]`;
/// rustdoc does not apply to macro-expanded items.
#[allow(missing_docs)]
#[prompt_router(vis = "pub")]
impl NaskServer {
    /// Vault orientation: layout, schema, and tool usage.
    #[prompt(
        name = "vault_guide",
        description = "Explain the vault layout, schema, and how to use the Nask tools"
    )]
    async fn vault_guide(&self) -> Result<Vec<PromptMessage>, McpError> {
        let text = prompt_text(
            resources::PROMPT_VAULT_GUIDE,
            &[("vault_root", &self.vault.root.display().to_string())],
        )?;
        Ok(vec![PromptMessage::new_text(Role::User, text)])
    }

    /// Draft a new architecture decision record.
    #[prompt(
        name = "new_adr",
        description = "Draft a new architecture decision record"
    )]
    async fn new_adr(
        &self,
        Parameters(args): Parameters<NewAdrArgs>,
    ) -> Result<GetPromptResult, McpError> {
        if args.title.trim().is_empty() {
            return Err(McpError::invalid_params(
                "title must not be empty",
                Some(json!({"prompt": "new_adr"})),
            ));
        }
        let status = args.status.as_deref().unwrap_or("proposed");
        let text = prompt_text(
            resources::PROMPT_NEW_ADR,
            &[("title", &args.title), ("status", status)],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Draft an ADR: {}", args.title)),
        )
    }

    /// Triage an issue: summarize its state and propose next steps.
    #[prompt(
        name = "triage_issue",
        description = "Triage an issue: summarize its state and propose next steps"
    )]
    async fn triage_issue(
        &self,
        Parameters(args): Parameters<TriageArgs>,
    ) -> Result<GetPromptResult, McpError> {
        // The lookup walks every issue file — blocking work on the
        // blocking pool.
        let vault = self.vault.clone();
        let needle = args.issue_id.clone();
        let issue = tokio::task::spawn_blocking(move || find_issue(&vault, &needle))
            .await
            .map_err(|join| crate::blocking_join_mcp_error("triage", &join))?
            .ok_or_else(|| {
                McpError::invalid_params(
                    format!("issue not found: {}", args.issue_id),
                    Some(json!({"prompt": "triage_issue", "issue_id": args.issue_id})),
                )
            })?;
        let status = issue.status.to_string();
        let text = prompt_text(
            resources::PROMPT_TRIAGE_ISSUE,
            &[
                ("id", &issue.id),
                ("title", &issue.title),
                ("status", &status),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Triage issue {}", issue.id)),
        )
    }
}

/// Render a bundled prompt resource with a string context; a prompt
/// template that cannot render is a server bug, surfaced as a
/// protocol-level invalid-params error.
fn prompt_text(template: &str, values: &[(&str, &str)]) -> Result<String, McpError> {
    resources::render_prompt(template, values)
        .map_err(|error| McpError::invalid_params(format!("prompt template error: {error}"), None))
}

/// Find one issue by id or a case-insensitive title substring; `None` when
/// nothing matches or the vault walk fails (best-effort tool helper).
fn find_issue(vault: &Vault, id_or_title: &str) -> Option<issue::Issue> {
    list_issues_on_disk(vault)
        .ok()?
        .into_iter()
        .find(|candidate| {
            candidate.id == id_or_title
                || candidate
                    .title
                    .to_lowercase()
                    .contains(&id_or_title.to_lowercase())
        })
}
