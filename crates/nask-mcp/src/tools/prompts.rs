// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! MCP prompts (user-invoked templates): `create_issue`, `file_finding`,
//! `new_adr`, `plan_work`, `triage_issue`, `vault_guide`.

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
    /// ADR status (default proposed).
    #[serde(default)]
    pub status: Option<String>,
}

/// Arguments for the `triage_issue` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct TriageArgs {
    /// Issue id, or a case-insensitive title substring.
    pub issue_id: String,
}

/// Arguments for the `create_issue` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct CreateIssueArgs {
    /// The issue title.
    pub title: String,
    /// Optional issue type from the vault type map; omit it for the vault default.
    #[serde(default)]
    pub issue_type: Option<String>,
}

/// Arguments for the `file_finding` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct FileFindingArgs {
    /// The finding summary used as the issue title.
    pub title: String,
    /// Optional severity: Blocker, Critical, Major, Minor, or SeverityUnassigned; omit it to assess from evidence.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub severity: Option<String>,
}

/// Arguments for the `plan_work` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct PlanWorkArgs {
    /// Issue id, or a case-insensitive title substring, to plan into slices.
    pub issue_id: String,
}

/// Severity values accepted by the `file_finding` prompt.
const FINDING_SEVERITIES: [&str; 5] = [
    "Blocker",
    "Critical",
    "Major",
    "Minor",
    "SeverityUnassigned",
];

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

    /// Capture a new issue: check for duplicates, create it from a bundled
    /// template, and report the new issue id.
    #[prompt(
        name = "create_issue",
        description = "Capture a new issue: check for duplicates, create it from a template, and report the new id"
    )]
    async fn create_issue(
        &self,
        Parameters(args): Parameters<CreateIssueArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.title,
            "create_issue",
            "title",
            "pass a non-empty issue title",
        )?;
        if let Some(value) = args.issue_type.as_deref() {
            require_non_blank(
                value,
                "create_issue",
                "issue_type",
                "omit it or pass a configured issue type",
            )?;
        }
        let vault = self.vault.clone();
        let requested = args
            .issue_type
            .as_deref()
            .map(str::trim)
            .map(str::to_string);
        let (issue_type, issue_types, default_type) = tokio::task::spawn_blocking(
            move || -> Result<(String, String, String), McpError> {
                let machine = vault.type_machine().map_err(|error| {
                    McpError::internal_error(
                        format!("create_issue type config: {error}"),
                        Some(json!({"prompt": "create_issue"})),
                    )
                })?;
                let valid_types = machine.valid_types();
                let default_type = machine.default_type().to_string();
                let issue_type = match requested {
                    Some(requested) => {
                        if machine.machine_for(&requested).is_err() {
                            return Err(McpError::invalid_params(
                                format!(
                                    "issue_type must be one of: {} (found {requested:?}); omit issue_type to use the default",
                                    valid_types.join(", ")
                                ),
                                Some(
                                    json!({"prompt": "create_issue", "issue_type": requested}),
                                ),
                            ));
                        }
                        requested
                    }
                    None => default_type.clone(),
                };
                Ok((issue_type, valid_types.join(", "), default_type))
            },
        )
        .await
        .map_err(|join| crate::blocking_join_mcp_error("create_issue", &join))??;
        let text = prompt_text(
            resources::PROMPT_CREATE_ISSUE,
            &[
                ("title", &args.title),
                ("type", &issue_type),
                ("issue_types", &issue_types),
                ("default_type", &default_type),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Capture issue: {}", args.title)),
        )
    }

    /// File a finding discovered during work with evidence, a severity,
    /// and a parent link.
    #[prompt(
        name = "file_finding",
        description = "File a finding discovered during work with evidence, a severity, and a parent link"
    )]
    async fn file_finding(
        &self,
        Parameters(args): Parameters<FileFindingArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.title,
            "file_finding",
            "title",
            "pass a non-empty finding summary",
        )?;
        let severity = match args.severity.as_deref() {
            Some(value) => {
                require_non_blank(
                    value,
                    "file_finding",
                    "severity",
                    "omit it or pass one of: Blocker, Critical, Major, Minor, SeverityUnassigned",
                )?;
                let severity = value.trim();
                if !FINDING_SEVERITIES.contains(&severity) {
                    return Err(McpError::invalid_params(
                        format!(
                            "severity must be one of: {} (found {severity:?})",
                            FINDING_SEVERITIES.join(", ")
                        ),
                        Some(json!({"prompt": "file_finding", "severity": severity})),
                    ));
                }
                severity.to_string()
            }
            None => "unspecified".to_string(),
        };
        let text = prompt_text(
            resources::PROMPT_FILE_FINDING,
            &[("title", &args.title), ("severity", &severity)],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("File finding: {}", args.title)),
        )
    }

    /// Plan and slice an issue into independent child issues with
    /// acceptance criteria.
    #[prompt(
        name = "plan_work",
        description = "Plan and slice an issue into independent child issues with acceptance criteria"
    )]
    async fn plan_work(
        &self,
        Parameters(args): Parameters<PlanWorkArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.issue_id,
            "plan_work",
            "issue_id",
            "pass a live issue id or a title substring",
        )?;
        let vault = self.vault.clone();
        let needle = args.issue_id.trim().to_string();
        let issue = tokio::task::spawn_blocking(move || lookup_issue(&vault, &needle))
            .await
            .map_err(|join| crate::blocking_join_mcp_error("plan_work", &join))?
            .map_err(|error| {
                McpError::internal_error(
                    format!("plan_work issue lookup failed: {error}"),
                    Some(json!({"prompt": "plan_work"})),
                )
            })?
            .ok_or_else(|| {
                McpError::invalid_params(
                    format!(
                        "issue not found: {}; list issues with the list tool and retry with a live issue id or a title substring",
                        args.issue_id.trim()
                    ),
                    Some(json!({"prompt": "plan_work", "issue_id": args.issue_id})),
                )
            })?;
        let status = issue.status.to_string();
        let text = prompt_text(
            resources::PROMPT_PLAN_WORK,
            &[
                ("id", &issue.id),
                ("title", &issue.title),
                ("status", &status),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Plan work for {}", issue.id)),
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

/// Reject a blank or whitespace-only prompt argument with an actionable
/// protocol error naming the argument and its correction.
fn require_non_blank(
    value: &str,
    prompt: &str,
    argument: &str,
    correction: &str,
) -> Result<(), McpError> {
    if value.trim().is_empty() {
        return Err(McpError::invalid_params(
            format!("{argument} must not be blank; {correction}"),
            Some(json!({"prompt": prompt, "argument": argument})),
        ));
    }
    Ok(())
}

/// Resolve an issue by exact id or case-insensitive title substring.
/// Lookup failures propagate so a vault read or parse error never reads
/// as a missing issue.
fn lookup_issue(
    vault: &Vault,
    id_or_title: &str,
) -> Result<Option<issue::Issue>, issue::IssueError> {
    let needle = id_or_title.to_lowercase();
    Ok(issue::list_issues(vault)?.into_iter().find(|candidate| {
        candidate.id == id_or_title || candidate.title.to_lowercase().contains(&needle)
    }))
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
