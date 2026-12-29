// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! MCP prompts (user-invoked templates): `create_issue`, `file_finding`,
//! `import_docs`, `link_records`, `new_adr`, `plan_work`, `repair_vault`,
//! `review_issue`, `search_vault`, `triage_issue`, `vault_guide`.

use nask_core::resources;
use rmcp::{
    ErrorData as McpError,
    handler::server::wrapper::Parameters,
    model::{GetPromptResult, PromptMessage, Role},
    prompt, prompt_router, schemars,
};
use serde::Deserialize;
use serde_json::json;

use nask_core::{
    doc,
    doctor::DoctorArea,
    graph::vault_relative_path,
    issue, query,
    schema::DocSchema,
    target::{self, Target, TargetError},
    vault::Vault,
    workflow::TypeMachine,
};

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

/// Arguments for the `review_issue` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct ReviewIssueArgs {
    /// Issue id, or a case-insensitive title substring, whose deliverable to review.
    pub issue_id: String,
}

/// Arguments for the `link_records` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct LinkRecordsArgs {
    /// Record to link from: an issue id, or a doc id or path.
    pub source: String,
    /// Record to link to: an issue id, a doc id or path, or an http or https URL for the related and link relations.
    pub target: String,
    /// Optional relation: related (default), link, wikilink, supersedes, or blocks.
    #[serde(default)]
    pub relation: Option<String>,
}

/// Arguments for the `repair_vault` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct RepairVaultArgs {
    /// Optional repair area: workflow, gating, layout, slugs, sections, templates, archive, managed, or index; omit it to run every area.
    #[serde(default)]
    pub area: Option<String>,
    /// Optional vault-relative doc or issue path to scope the checks and repairs to.
    #[serde(default)]
    pub path: Option<String>,
}

/// Arguments for the `search_vault` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct SearchVaultArgs {
    /// Query DSL string: free text, field filters, quoted phrases, and OR or NOT terms.
    pub query: String,
    /// Optional corpus: all (default), docs, or issues.
    #[serde(default)]
    pub scope: Option<String>,
}

/// Arguments for the `import_docs` prompt.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct ImportDocsArgs {
    /// Vault-relative path of the Markdown file to import.
    pub path: String,
    /// Optional doc type for a file registered in place outside the docs tree; omit it for the route default (a docs-tree file takes its own declared type or the schema default, and a registered file imports as raw).
    #[serde(default)]
    pub doc_type: Option<String>,
}

/// Severity values accepted by the `file_finding` prompt.
const FINDING_SEVERITIES: [&str; 5] = [
    "Blocker",
    "Critical",
    "Major",
    "Minor",
    "SeverityUnassigned",
];

/// Relation values accepted by the `link_records` prompt.
const LINK_RELATIONS: [&str; 5] = ["related", "link", "wikilink", "supersedes", "blocks"];

/// Search corpus scopes accepted by the `search_vault` prompt.
const SEARCH_SCOPES: [&str; 3] = ["all", "docs", "issues"];

/// The vault-derived context shared by the type-aware workflow prompts:
/// the sorted issue type names, the default type, and the project
/// requirement.
struct PromptVaultContext {
    issue_types: String,
    default_type: String,
    project_note: String,
}

impl PromptVaultContext {
    fn new(machine: &TypeMachine, vault: &Vault) -> Self {
        Self {
            issue_types: machine.valid_types().join(", "),
            default_type: machine.default_type().to_string(),
            project_note: project_note(vault),
        }
    }
}

/// The resolution of a `plan_work` issue argument.
enum IssueLookup {
    Found(Box<issue::Issue>),
    NotFound,
    Ambiguous(Vec<issue::Issue>),
}

/// Whether an issue's type can parent children under the vault's type
/// map: a leaf type cannot parent, a configured non-leaf type can, and
/// an unconfigured type is rejected as a parent by `issue_create`.
enum ParentCapability {
    Leaf,
    Parent,
    Unconfigured,
}

/// The resolved `plan_work` target, carrying the parent capability of
/// the issue's type and the vault project note.
enum PlanTarget {
    Found {
        issue: Box<issue::Issue>,
        parent: ParentCapability,
        project_note: String,
    },
    NotFound,
    Ambiguous(Vec<issue::Issue>),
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
        let (issue_type, context) = tokio::task::spawn_blocking(
            move || -> Result<(String, PromptVaultContext), McpError> {
                let machine = vault.type_machine().map_err(|error| {
                    McpError::internal_error(
                        format!("create_issue type config: {error}"),
                        Some(json!({"prompt": "create_issue"})),
                    )
                })?;
                let issue_type = match requested {
                    Some(requested) => {
                        if machine.machine_for(&requested).is_err() {
                            return Err(McpError::invalid_params(
                                format!(
                                    "issue_type must be one of: {} (found {requested:?}); omit issue_type to use the default",
                                    machine.valid_types().join(", ")
                                ),
                                Some(
                                    json!({"prompt": "create_issue", "issue_type": requested}),
                                ),
                            ));
                        }
                        requested
                    }
                    None => machine.default_type().to_string(),
                };
                Ok((issue_type, PromptVaultContext::new(&machine, &vault)))
            },
        )
        .await
        .map_err(|join| crate::blocking_join_mcp_error("create_issue", &join))??;
        let text = prompt_text(
            resources::PROMPT_CREATE_ISSUE,
            &[
                ("title", &args.title),
                ("type", &issue_type),
                ("issue_types", &context.issue_types),
                ("default_type", &context.default_type),
                ("project_note", &context.project_note),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Capture issue: {}", args.title)),
        )
    }

    /// File a finding discovered during work with evidence, a severity,
    /// and an optional parent link.
    #[prompt(
        name = "file_finding",
        description = "File a finding discovered during work with evidence and a severity, optionally under a parent issue"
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
        let severity_clause = match args.severity.as_deref() {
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
                format!("Set the severity field to {severity}.")
            }
            None => "Assess the severity from the evidence using Blocker, Critical, Major, Minor, or SeverityUnassigned, and set that value before creating.".to_string(),
        };
        let vault = self.vault.clone();
        let context =
            tokio::task::spawn_blocking(move || -> Result<PromptVaultContext, McpError> {
                let machine = vault.type_machine().map_err(|error| {
                    McpError::internal_error(
                        format!("file_finding type config: {error}"),
                        Some(json!({"prompt": "file_finding"})),
                    )
                })?;
                Ok(PromptVaultContext::new(&machine, &vault))
            })
            .await
            .map_err(|join| crate::blocking_join_mcp_error("file_finding", &join))??;
        let text = prompt_text(
            resources::PROMPT_FILE_FINDING,
            &[
                ("title", &args.title),
                ("issue_types", &context.issue_types),
                ("default_type", &context.default_type),
                ("project_note", &context.project_note),
                ("severity_clause", &severity_clause),
            ],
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
        let target = tokio::task::spawn_blocking(move || -> Result<PlanTarget, McpError> {
            let lookup = lookup_issue(&vault, &needle).map_err(|error| {
                McpError::internal_error(
                    format!("plan_work issue lookup failed: {error}"),
                    Some(json!({"prompt": "plan_work"})),
                )
            })?;
            Ok(match lookup {
                IssueLookup::Found(issue) => {
                    let machine = vault.type_machine().map_err(|error| {
                        McpError::internal_error(
                            format!("plan_work type config: {error}"),
                            Some(json!({"prompt": "plan_work"})),
                        )
                    })?;
                    let parent = match machine.machine_for(&issue.r#type) {
                        Ok(config) if config.leaf => ParentCapability::Leaf,
                        Ok(_) => ParentCapability::Parent,
                        Err(_) => ParentCapability::Unconfigured,
                    };
                    PlanTarget::Found {
                        issue,
                        parent,
                        project_note: project_note(&vault),
                    }
                }
                IssueLookup::NotFound => PlanTarget::NotFound,
                IssueLookup::Ambiguous(candidates) => PlanTarget::Ambiguous(candidates),
            })
        })
        .await
        .map_err(|join| crate::blocking_join_mcp_error("plan_work", &join))??;
        let (issue, parent, project_note) = match target {
            PlanTarget::Found {
                issue,
                parent,
                project_note,
            } => (issue, parent, project_note),
            PlanTarget::NotFound => {
                return Err(McpError::invalid_params(
                    format!(
                        "issue not found: {}; list issues with the list tool and retry with a live issue id or a title substring",
                        args.issue_id.trim()
                    ),
                    Some(json!({"prompt": "plan_work", "issue_id": args.issue_id})),
                ));
            }
            PlanTarget::Ambiguous(candidates) => {
                let listed: Vec<String> = candidates
                    .iter()
                    .map(|candidate| format!("{} — {}", candidate.id, candidate.title))
                    .collect();
                let candidate_ids: Vec<&str> = candidates
                    .iter()
                    .map(|candidate| candidate.id.as_str())
                    .collect();
                return Err(McpError::invalid_params(
                    format!(
                        "issue_id matches multiple issues: {}; pass an exact issue id or a more distinctive title substring",
                        listed.join("; ")
                    ),
                    Some(json!({
                        "prompt": "plan_work",
                        "issue_id": args.issue_id,
                        "candidates": candidate_ids,
                    })),
                ));
            }
        };
        let parent_clause = match parent {
            ParentCapability::Leaf => format!(
                "Issue {} has leaf type {}, which cannot parent children: present the plan without filing child issues, or re-home the work under a non-leaf parent first.",
                issue.id, issue.r#type
            ),
            ParentCapability::Parent => format!(
                "Issue {} has type {}, which can parent children.",
                issue.id, issue.r#type
            ),
            ParentCapability::Unconfigured => format!(
                "Issue {} has type {}, which the vault's type map does not configure: issue_create rejects an unconfigured parent type, so present the plan without filing child issues or re-home the work under a configured non-leaf parent first.",
                issue.id, issue.r#type
            ),
        };
        let status = issue.status.to_string();
        let text = prompt_text(
            resources::PROMPT_PLAN_WORK,
            &[
                ("id", &issue.id),
                ("title", &issue.title),
                ("type", &issue.r#type),
                ("status", &status),
                ("parent_clause", &parent_clause),
                ("project_note", &project_note),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Plan work for {}", issue.id)),
        )
    }

    /// Review an issue's deliverable vault-side: read the issue and its
    /// linked documents, run `validate`, and leave findings through
    /// `comments` or the `file_finding` workflow.
    #[prompt(
        name = "review_issue",
        description = "Review an issue's deliverable vault-side: read the issue and its linked documents, run validate, and leave findings through comments or the file_finding workflow"
    )]
    async fn review_issue(
        &self,
        Parameters(args): Parameters<ReviewIssueArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.issue_id,
            "review_issue",
            "issue_id",
            "pass a live issue id or a title substring",
        )?;
        let issue = resolve_prompt_issue(&self.vault, "review_issue", &args.issue_id).await?;
        let status = issue.status.to_string();
        let text = prompt_text(
            resources::PROMPT_REVIEW_ISSUE,
            &[
                ("id", &issue.id),
                ("title", &issue.title),
                ("type", &issue.r#type),
                ("status", &status),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Review issue {}", issue.id)),
        )
    }

    /// Relate or link two records, choosing the matching link,
    /// relationship, supersedes, or dependency operation.
    #[prompt(
        name = "link_records",
        description = "Relate or link two records, choosing the matching link, relationship, supersedes, or dependency operation"
    )]
    async fn link_records(
        &self,
        Parameters(args): Parameters<LinkRecordsArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.source,
            "link_records",
            "source",
            "pass a live issue id, a doc id, or a doc path",
        )?;
        require_non_blank(
            &args.target,
            "link_records",
            "target",
            "pass a live issue id, a doc id or path, or an http or https URL",
        )?;
        let relation = match args.relation.as_deref() {
            Some(value) => {
                require_non_blank(
                    value,
                    "link_records",
                    "relation",
                    "omit it or pass one of: related, link, wikilink, supersedes, blocks",
                )?;
                let relation = value.trim();
                if !LINK_RELATIONS.contains(&relation) {
                    return Err(McpError::invalid_params(
                        format!(
                            "relation must be one of: {} (found {relation:?})",
                            LINK_RELATIONS.join(", ")
                        ),
                        Some(json!({"prompt": "link_records", "relation": relation})),
                    ));
                }
                relation.to_string()
            }
            None => "related".to_string(),
        };
        let vault = self.vault.clone();
        let source = args.source.trim().to_string();
        let target = args.target.trim().to_string();
        let relation_for_lookup = relation.clone();
        let pair = tokio::task::spawn_blocking(move || {
            resolve_link_pair(
                &vault,
                "link_records",
                &source,
                &target,
                &relation_for_lookup,
            )
        })
        .await
        .map_err(|join| crate::blocking_join_mcp_error("link_records", &join))??;
        let op_clause = link_op_clause(&relation, &pair.source.label, &pair.target.label);
        let text = prompt_text(
            resources::PROMPT_LINK_RECORDS,
            &[
                ("source", &pair.source.label),
                ("source_kind", pair.source.kind),
                ("target", &pair.target.label),
                ("target_kind", pair.target.kind),
                ("relation", &relation),
                ("op_clause", &op_clause),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)]).with_description(
                format!(
                    "Link records: {} to {}",
                    pair.source.label, pair.target.label
                ),
            ),
        )
    }

    /// Check vault health and repair findings with `doctor_fix`,
    /// `vault_fmt`, and `validate`.
    #[prompt(
        name = "repair_vault",
        description = "Check vault health and repair findings with doctor_fix, vault_fmt, and validate"
    )]
    async fn repair_vault(
        &self,
        Parameters(args): Parameters<RepairVaultArgs>,
    ) -> Result<GetPromptResult, McpError> {
        let valid_areas: Vec<&str> = DoctorArea::ALL
            .iter()
            .map(|area| area.wire_name())
            .collect();
        let area = match args.area.as_deref() {
            Some(value) => {
                require_non_blank(
                    value,
                    "repair_vault",
                    "area",
                    &format!("omit it or pass one of: {}", valid_areas.join(", ")),
                )?;
                let name = value.trim();
                if DoctorArea::from_wire(name).is_none() {
                    return Err(McpError::invalid_params(
                        format!(
                            "area must be one of: {} (found {name:?}); omit area to run every area",
                            valid_areas.join(", ")
                        ),
                        Some(json!({"prompt": "repair_vault", "area": name})),
                    ));
                }
                Some(name.to_string())
            }
            None => None,
        };
        let path = match args.path.as_deref() {
            Some(value) => {
                require_non_blank(
                    value,
                    "repair_vault",
                    "path",
                    "omit it or pass a vault-relative doc or issue path",
                )?;
                let vault = self.vault.clone();
                let input = value.trim().to_string();
                let scoped = tokio::task::spawn_blocking(move || -> Result<String, McpError> {
                    let resolved =
                        resolve_record_argument(&vault, "repair_vault", "path", &input)?;
                    match resolved {
                        Target::ImportedDoc { path, .. } | Target::LiveIssue { path, .. } => {
                            Ok(vault_relative_path(&vault, &path))
                        }
                        other => Err(McpError::invalid_params(
                            format!(
                                "path must resolve to a doc or an issue (found {} at {}); pass a doc or issue path",
                                other.kind().describe(),
                                prompt_record(&vault, &other).label
                            ),
                            Some(json!({
                                "prompt": "repair_vault",
                                "argument": "path",
                                "input": input,
                            })),
                        )),
                    }
                })
                .await
                .map_err(|join| crate::blocking_join_mcp_error("repair_vault", &join))??;
                Some(scoped)
            }
            None => None,
        };
        if let (Some(area_name), Some(_)) = (area.as_deref(), path.as_ref())
            && area_name != "sections"
        {
            return Err(McpError::invalid_params(
                format!(
                    "path scopes only the sections repair: area {area_name} is vault-level; omit area to use the document scope or omit path to run the vault-level repair"
                ),
                Some(json!({"prompt": "repair_vault", "area": area_name, "path": args.path})),
            ));
        }
        let scope_clause = match (area.as_deref(), path.as_deref()) {
            (None, None) => "Scope: the whole vault across every repair area.".to_string(),
            (Some(area_name), None) => {
                format!("Scope: the whole vault, restricted to the {area_name} repair area.")
            }
            (_, Some(path)) => {
                format!("Scope: the document scope at {path} for the sections repair.")
            }
        };
        let text = prompt_text(
            resources::PROMPT_REPAIR_VAULT,
            &[("scope_clause", &scope_clause)],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Repair vault health: {scope_clause}")),
        )
    }

    /// Search and query the vault with the query DSL and list structured
    /// records.
    #[prompt(
        name = "search_vault",
        description = "Search and query the vault with the query DSL and list structured records"
    )]
    async fn search_vault(
        &self,
        Parameters(args): Parameters<SearchVaultArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.query,
            "search_vault",
            "query",
            "pass a query such as type:adr or a quoted phrase",
        )?;
        let query = args.query.trim().to_string();
        if let Err(error) = query::parse_query(&query) {
            return Err(McpError::invalid_params(
                format!(
                    "query is not valid query syntax: {error}; fix the expression against nask://reference/query-dsl and retry"
                ),
                Some(json!({"prompt": "search_vault", "argument": "query", "query": query})),
            ));
        }
        let scope = match args.scope.as_deref() {
            Some(value) => {
                require_non_blank(
                    value,
                    "search_vault",
                    "scope",
                    "omit it or pass one of: all, docs, issues",
                )?;
                let scope = value.trim();
                if !SEARCH_SCOPES.contains(&scope) {
                    return Err(McpError::invalid_params(
                        format!(
                            "scope must be one of: {} (found {scope:?})",
                            SEARCH_SCOPES.join(", ")
                        ),
                        Some(json!({"prompt": "search_vault", "scope": scope})),
                    ));
                }
                scope.to_string()
            }
            None => "all".to_string(),
        };
        let text = prompt_text(
            resources::PROMPT_SEARCH_VAULT,
            &[("query", &query), ("scope", &scope)],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Search vault: {query}")),
        )
    }

    /// Import a foreign Markdown file as a nask doc with `doc_import` and
    /// validate the result.
    #[prompt(
        name = "import_docs",
        description = "Import a foreign Markdown file as a nask doc with doc_import and validate the result"
    )]
    async fn import_docs(
        &self,
        Parameters(args): Parameters<ImportDocsArgs>,
    ) -> Result<GetPromptResult, McpError> {
        require_non_blank(
            &args.path,
            "import_docs",
            "path",
            "pass a vault-relative path to one Markdown file",
        )?;
        if let Some(value) = args.doc_type.as_deref() {
            require_non_blank(
                value,
                "import_docs",
                "doc_type",
                "omit it or pass one of the vault's configured doc types",
            )?;
        }
        let vault = self.vault.clone();
        let input = args.path.trim().to_string();
        let doc_type = args
            .doc_type
            .as_deref()
            .map(|value| value.trim().to_string());
        let resolved =
            tokio::task::spawn_blocking(move || -> Result<(String, String, String), McpError> {
                let (target, path) = resolve_import_file(&vault, &input)?;
                let schema = doc::load_schema(&vault).map_err(|error| {
                    McpError::internal_error(
                        format!("import_docs schema load failed: {error}"),
                        Some(json!({"prompt": "import_docs"})),
                    )
                })?;
                let type_clause =
                    import_type_clause(target.route, &path, doc_type.as_deref(), &schema)?;
                Ok((path, target.route.as_str().to_string(), type_clause))
            })
            .await
            .map_err(|join| crate::blocking_join_mcp_error("import_docs", &join))??;
        let (path, route, type_clause) = resolved;
        let text = prompt_text(
            resources::PROMPT_IMPORT_DOCS,
            &[
                ("path", &path),
                ("route", &route),
                ("type_clause", &type_clause),
            ],
        )?;
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(format!("Import docs: {path}")),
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

/// Resolve an issue by an exact id (case-insensitive) or a
/// case-insensitive title substring. Multiple title matches come back
/// together so an ambiguous needle is rejected instead of resolved to
/// the first match; lookup failures propagate so a vault read or parse
/// error never reads as a missing issue.
fn lookup_issue(vault: &Vault, id_or_title: &str) -> Result<IssueLookup, issue::IssueError> {
    let needle = id_or_title.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(IssueLookup::NotFound);
    }
    let issues = issue::list_issues(vault)?;
    if let Some(exact) = issues
        .iter()
        .find(|candidate| candidate.id.to_lowercase() == needle)
    {
        return Ok(IssueLookup::Found(Box::new(exact.clone())));
    }
    let mut matches: Vec<issue::Issue> = issues
        .into_iter()
        .filter(|candidate| candidate.title.to_lowercase().contains(&needle))
        .collect();
    match matches.len() {
        0 => Ok(IssueLookup::NotFound),
        1 => Ok(matches.pop().map_or(IssueLookup::NotFound, |issue| {
            IssueLookup::Found(Box::new(issue))
        })),
        _ => Ok(IssueLookup::Ambiguous(matches)),
    }
}

/// State the vault's project requirement for prompts that call
/// `issue_create`.
fn project_note(vault: &Vault) -> String {
    match vault.projects() {
        Some(projects) => format!(
            "This vault requires project on every issue; pass one of the configured projects: {}.",
            projects.join(", ")
        ),
        None => "This vault configures no projects; pass project only when the request names one."
            .to_string(),
    }
}

/// Resolve one `import_docs` path, enforcing the regular `.md` file rule
/// and returning the resolved target beside its vault-relative path.
fn resolve_import_file(
    vault: &Vault,
    input: &str,
) -> Result<(doc::ImportTarget, String), McpError> {
    let target = match doc::resolve_import(vault, input) {
        Ok(target) => target,
        Err(error @ (doc::DocError::NotFound(_) | doc::DocError::EntryPath { .. })) => {
            return Err(McpError::invalid_params(
                format!(
                    "path is not importable: {error}; pass one vault-relative Markdown file path under the vault root (issues and storage paths are not importable)"
                ),
                Some(json!({"prompt": "import_docs", "argument": "path", "input": input})),
            ));
        }
        Err(error) => {
            return Err(McpError::internal_error(
                format!("import_docs path lookup failed: {error}"),
                Some(json!({"prompt": "import_docs"})),
            ));
        }
    };
    let path = vault_relative_path(vault, &target.path);
    let metadata = std::fs::metadata(&target.path).map_err(|error| {
        McpError::internal_error(
            format!("import_docs path check failed: {error}"),
            Some(json!({"prompt": "import_docs"})),
        )
    })?;
    if !metadata.is_file() {
        return Err(McpError::invalid_params(
            format!("path must name a regular Markdown file: {path} is not a regular file"),
            Some(json!({"prompt": "import_docs", "argument": "path", "input": input})),
        ));
    }
    if target.path.extension().and_then(std::ffi::OsStr::to_str) != Some("md") {
        return Err(McpError::invalid_params(
            format!("path must name a Markdown file ending in .md: {path} is not a Markdown file"),
            Some(json!({"prompt": "import_docs", "argument": "path", "input": input})),
        ));
    }
    Ok((target, path))
}

/// Validate the requested `doc_type` against the live route and schema, and
/// return the route-specific type clause rendered into the prompt.
fn import_type_clause(
    route: doc::ImportRoute,
    path: &str,
    doc_type: Option<&str>,
    schema: &DocSchema,
) -> Result<String, McpError> {
    match (route, doc_type) {
        (doc::ImportRoute::Frontmatter, Some(_)) => Err(McpError::invalid_params(
            format!(
                "doc_type must not be passed for a docs-tree file: {path} is in the docs tree, so its type comes from its own frontmatter; omit doc_type (use raw for the shape-free caliber) or register the file in place to declare a type"
            ),
            Some(json!({"prompt": "import_docs", "argument": "doc_type", "input": path})),
        )),
        (doc::ImportRoute::Register, Some(requested)) => {
            if !schema.doc_types.contains_key(requested) {
                let valid: Vec<&str> = schema.doc_types.keys().map(String::as_str).collect();
                return Err(McpError::invalid_params(
                    format!(
                        "doc_type must be one of: {} (found {requested:?}); omit doc_type to import as raw",
                        valid.join(", ")
                    ),
                    Some(json!({"prompt": "import_docs", "doc_type": requested})),
                ));
            }
            Ok(format!(
                "Pass doc_type \"{requested}\" on the import to declare that type."
            ))
        }
        (doc::ImportRoute::Register, None) => Ok("Do not pass doc_type: the register route imports the file as raw; omitting doc_type on an already-registered path resets its declared type to raw.".to_string()),
        (doc::ImportRoute::Frontmatter, None) => Ok(format!(
            "Do not pass doc_type: a docs-tree file takes its type from its own frontmatter when the schema knows that type, and otherwise imports as the schema default type {}.",
            default_doc_type_label(schema)
        )),
    }
}

/// The doc type a docs-tree import falls back to when the file's declared
/// type is missing or unknown: `doc` when the schema declares it, else the
/// first configured type.
fn default_doc_type_label(schema: &DocSchema) -> String {
    if schema.doc_types.contains_key("doc") {
        "doc".to_string()
    } else {
        schema
            .doc_types
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "doc".to_string())
    }
}

/// Resolve a prompt's issue argument to a live issue, rejecting an unknown
/// or ambiguous reference with an actionable protocol error and propagating
/// lookup failures.
async fn resolve_prompt_issue(
    vault: &Vault,
    prompt: &'static str,
    raw: &str,
) -> Result<issue::Issue, McpError> {
    let vault = vault.clone();
    let needle = raw.trim().to_string();
    let lookup = tokio::task::spawn_blocking(move || lookup_issue(&vault, &needle))
        .await
        .map_err(|join| crate::blocking_join_mcp_error(prompt, &join))?;
    let lookup = lookup.map_err(|error| {
        McpError::internal_error(
            format!("{prompt} issue lookup failed: {error}"),
            Some(json!({"prompt": prompt})),
        )
    })?;
    match lookup {
        IssueLookup::Found(issue) => Ok(*issue),
        IssueLookup::NotFound => Err(McpError::invalid_params(
            format!(
                "issue not found: {}; list issues with the list tool and retry with a live issue id or a title substring",
                raw.trim()
            ),
            Some(json!({"prompt": prompt, "issue_id": raw})),
        )),
        IssueLookup::Ambiguous(candidates) => {
            let listed: Vec<String> = candidates
                .iter()
                .map(|candidate| format!("{} — {}", candidate.id, candidate.title))
                .collect();
            let candidate_ids: Vec<&str> = candidates
                .iter()
                .map(|candidate| candidate.id.as_str())
                .collect();
            Err(McpError::invalid_params(
                format!(
                    "issue_id matches multiple issues: {}; pass an exact issue id or a more distinctive title substring",
                    listed.join("; ")
                ),
                Some(json!({
                    "prompt": prompt,
                    "issue_id": raw,
                    "candidates": candidate_ids,
                })),
            ))
        }
    }
}

/// A record resolved for the `link_records` prompt: the display label and
/// the target-kind wire token (or `URL` for an external link target).
struct PromptRecord {
    label: String,
    kind: &'static str,
}

/// The resolved endpoints of one `link_records` request.
struct LinkPair {
    source: PromptRecord,
    target: PromptRecord,
}

/// Resolve one prompt record reference through the shared target resolver,
/// turning a lookup failure into an internal error and a bad reference
/// into an invalid-params rejection naming the argument.
fn resolve_record_argument(
    vault: &Vault,
    prompt: &str,
    argument: &str,
    input: &str,
) -> Result<Target, McpError> {
    match target::resolve(vault, input) {
        Ok(target) => Ok(target),
        Err(error @ (TargetError::Io(_) | TargetError::Source(_))) => {
            Err(McpError::internal_error(
                format!("{prompt} {argument} lookup failed: {error}"),
                Some(json!({"prompt": prompt, "argument": argument})),
            ))
        }
        Err(error @ TargetError::Ambiguous { .. }) => Err(McpError::invalid_params(
            format!("{argument} is ambiguous: {error}; pass an exact id or path"),
            Some(json!({"prompt": prompt, "argument": argument, "input": input})),
        )),
        Err(
            error @ (TargetError::NotFound(_)
            | TargetError::InvalidPath(_)
            | TargetError::WrongKind { .. }),
        ) => Err(McpError::invalid_params(
            format!(
                "{argument} is not a valid record reference: {error}; list records with the list tool and retry with an exact id or path"
            ),
            Some(json!({"prompt": prompt, "argument": argument, "input": input})),
        )),
    }
}

/// The display label for a resolved record: the vault-relative path for a
/// doc or plain file, the id for an issue.
fn prompt_record(vault: &Vault, target: &Target) -> PromptRecord {
    let label = match target {
        Target::ImportedDoc { path, .. } | Target::PlainMarkdown { path } => {
            vault_relative_path(vault, path)
        }
        Target::LiveIssue { id, .. } | Target::ArchivedIssue { id, .. } => id.clone(),
    };
    PromptRecord {
        label,
        kind: target.kind().wire_name(),
    }
}

/// Whether a resolved target is an issue (live or archived).
const fn is_issue_target(target: &Target) -> bool {
    matches!(
        target,
        Target::LiveIssue { .. } | Target::ArchivedIssue { .. }
    )
}

/// Whether two resolved targets address the same record. Archived issues
/// share the archive log path, so their record identity is the id.
fn same_record(left: &Target, right: &Target) -> bool {
    match (left, right) {
        (Target::ArchivedIssue { id: left, .. }, Target::ArchivedIssue { id: right, .. }) => {
            left == right
        }
        _ => left.kind() == right.kind() && left.path() == right.path(),
    }
}

/// Whether a resolved target is a registered in-place file.
fn is_registered_file(vault: &Vault, target: &Target) -> bool {
    target.protection_context(vault).is_registered()
}

/// Validate both `link_records` endpoints for the requested relation and
/// resolve their display labels.
fn resolve_link_pair(
    vault: &Vault,
    prompt: &str,
    source: &str,
    target: &str,
    relation: &str,
) -> Result<LinkPair, McpError> {
    let source_target = resolve_record_argument(vault, prompt, "source", source)?;
    let source_record = prompt_record(vault, &source_target);
    if matches!(source_target, Target::PlainMarkdown { .. }) {
        return Err(McpError::invalid_params(
            format!(
                "source must resolve to a doc or an issue (found a plain Markdown file at {}); import it with doc_import or pass a doc or issue reference",
                source_record.label
            ),
            Some(json!({"prompt": prompt, "argument": "source", "input": source})),
        ));
    }
    if matches!(relation, "link" | "wikilink")
        && matches!(source_target, Target::ArchivedIssue { .. })
    {
        return Err(McpError::invalid_params(
            format!(
                "archived issues accept only relationship and line operations: source must be a live issue or a doc for the {relation} relation; use related or supersedes instead"
            ),
            Some(json!({"prompt": prompt, "argument": "source", "input": source})),
        ));
    }
    if relation == "blocks" && !is_issue_target(&source_target) {
        return Err(McpError::invalid_params(
            format!(
                "blocks links issue to issue: source must resolve to an issue (found a {})",
                source_record.kind
            ),
            Some(json!({"prompt": prompt, "argument": "source", "input": source})),
        ));
    }
    if relation == "supersedes" && is_registered_file(vault, &source_target) {
        return Err(McpError::invalid_params(
            format!(
                "supersedes needs a frontmatter id: source {} is a registered file and carries no frontmatter; pass a docs-tree doc or an issue instead",
                source_record.label
            ),
            Some(json!({"prompt": prompt, "argument": "source", "input": source})),
        ));
    }

    let (target_record, target_target) = resolve_link_target(vault, prompt, target, relation)?;
    if let Some(target_target) = target_target
        && same_record(&source_target, &target_target)
    {
        return Err(McpError::invalid_params(
            format!(
                "source and target resolve to the same record ({}); choose two distinct records",
                source_record.label
            ),
            Some(json!({"prompt": prompt, "argument": "target", "input": target})),
        ));
    }
    Ok(LinkPair {
        source: source_record,
        target: target_record,
    })
}

/// Resolve and validate the `target` endpoint of a `link_records`
/// request; a URL target returns no resolved vault target.
fn resolve_link_target(
    vault: &Vault,
    prompt: &str,
    target: &str,
    relation: &str,
) -> Result<(PromptRecord, Option<Target>), McpError> {
    let is_url = target.starts_with("http://") || target.starts_with("https://");
    if is_url {
        if target
            .split_once("://")
            .is_none_or(|(_, remainder)| remainder.is_empty())
        {
            return Err(McpError::invalid_params(
                format!(
                    "target {target:?} is not a valid URL: pass an http or https URL with a host, or a doc or issue reference"
                ),
                Some(json!({"prompt": prompt, "argument": "target", "input": target})),
            ));
        }
        if !matches!(relation, "related" | "link") {
            return Err(McpError::invalid_params(
                format!(
                    "target is a URL: the {relation} relation needs a vault record; use related or link for a URL, or pass a doc or issue reference instead"
                ),
                Some(json!({"prompt": prompt, "argument": "target", "input": target})),
            ));
        }
        return Ok((
            PromptRecord {
                label: target.to_string(),
                kind: "URL",
            },
            None,
        ));
    }

    let resolved = resolve_record_argument(vault, prompt, "target", target)?;
    let record = prompt_record(vault, &resolved);
    if matches!(resolved, Target::PlainMarkdown { .. }) {
        return Err(McpError::invalid_params(
            format!(
                "target must resolve to a doc or an issue (found a plain Markdown file at {}); import it with doc_import or pass a doc or issue reference",
                record.label
            ),
            Some(json!({"prompt": prompt, "argument": "target", "input": target})),
        ));
    }
    if relation == "supersedes" && is_registered_file(vault, &resolved) {
        return Err(McpError::invalid_params(
            format!(
                "supersedes needs a frontmatter id: target {} is a registered file and carries no frontmatter; pass a docs-tree doc or an issue instead",
                record.label
            ),
            Some(json!({"prompt": prompt, "argument": "target", "input": target})),
        ));
    }
    match relation {
        "blocks" if !is_issue_target(&resolved) => {
            return Err(McpError::invalid_params(
                format!(
                    "blocks links issue to issue: target must resolve to an issue (found a {})",
                    record.kind
                ),
                Some(json!({"prompt": prompt, "argument": "target", "input": target})),
            ));
        }
        "link" if is_issue_target(&resolved) => {
            return Err(McpError::invalid_params(
                "link writes a Markdown link to a doc or a URL: target is an issue, so use the wikilink relation".to_string(),
                Some(json!({"prompt": prompt, "argument": "target", "input": target})),
            ));
        }
        _ => {}
    }
    Ok((record, Some(resolved)))
}

/// The relation-specific instruction line rendered into `link_records`.
fn link_op_clause(relation: &str, source: &str, target: &str) -> String {
    match relation {
        "link" => format!(
            "Call the edit tool with target {source} and a link_add operation carrying label, uri set to {target}, and the target section's path; a doc target is written in canonical source-relative form and a URL stays verbatim."
        ),
        "wikilink" => format!(
            "Call the edit tool with target {source} and a wikilink_add operation carrying target {target}, an optional alias, and the target section's path."
        ),
        "supersedes" => format!(
            "Call the edit tool with target {source} and a solo supersedes_add operation carrying target {target} and the source's current expect_version (the op is token-mandatory); the target's superseded_by list stays in sync."
        ),
        "blocks" => format!(
            "Call the edit tool with target {source} and a solo deps_add operation carrying target {target}; the target's blocks list stays in sync."
        ),
        _ => format!(
            "Call the edit tool with target {source} and a related_add operation naming {target} through the issue, doc, or uri field that matches its kind, with an optional label; docs gain a ## Related entry and issues gain a history entry."
        ),
    }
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
