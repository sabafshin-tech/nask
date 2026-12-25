// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The unified `list` tool: ONE listing surface
//! over docs and issues, kind-discriminated on the wire.
//!
//! The doc arm is a per-file resilient listing with a loud `doc_type`
//! gate and a limit/offset window; the issue arm offers the
//! filter/sort/limit seam plus `issue_type` filter and `label`/`reverse`,
//! all running through the shared core `filter_issues`/`sort_issues` so
//! the transports cannot drift; the ready arm is the same pipeline with
//! the derived readiness filter applied — the issues with no open
//! blockers, from the shared readiness predicate. Kind-scoped parameters
//! are rejected loudly on the wrong kind, and the result is the
//! kind-tagged [`nask_api::ListBody`] union beside the shared
//! [`nask_api::PageInfo`] window.

use nask_api::{DocListError, ListBody, ListResult, PageInfo, UnimportedDocSummary};
use nask_core::{
    doc, graph::vault_relative_path, issue, readiness, unified, workflow::TypeMachine,
};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::{
    NaskServer, list_issues_on_disk,
    tools::{
        docs::summarize_doc,
        issues::{list_issues_with_archive, summarize_issue},
    },
};

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = listing_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// List docs or issues, selected by `kind`.
    #[tool(
        description = "List docs or issues by kind, with type/status/label/parent filters, sort, and limit/offset pagination; unparseable doc files ride errors, while the issue and ready listings abort on a malformed issue. Details: nask://guide/search.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn list(
        &self,
        Parameters(args): Parameters<ListArgs>,
    ) -> Result<Json<ListResult>, crate::tools::ToolError> {
        // Every arm walks and reads the corpus — the doc arm parses every
        // doc file, the issue and ready arms read every issue plus the
        // archive log — blocking work that must not sit on a runtime
        // thread: run it on the blocking pool.
        let vault = self.vault.clone();
        let result =
            tokio::task::spawn_blocking(move || -> Result<ListResult, crate::tools::ToolError> {
                match args.kind {
                    ListKind::Doc => {
                        args.reject_issue_side_params()?;
                        if let Some(wanted) = args.doc_type.as_deref() {
                            doc::validate_doc_type(&vault, wanted)
                                .map_err(crate::tools::ToolError::rejection)?;
                        }
                        let (limit, offset) = args.window();
                        let register = doc::DocRegister::load(&vault);
                        let report = doc::list_docs_with_register(
                            &vault,
                            &register,
                            args.doc_type.as_deref(),
                        )
                        .map_err(crate::tools::ToolError::rejection)?;
                        let total = report.docs.len();
                        let docs = unified::paginate(report.docs, Some(limit), offset)
                            // List failures ride the ONE envelope.
                            .map_err(crate::tools::ToolError::rejection)?
                            .iter()
                            .map(|doc| summarize_doc(&vault, &register, doc))
                            .collect();
                        Ok(ListResult {
                            body: ListBody::Doc {
                                docs,
                                unimported: report
                                    .unimported
                                    .iter()
                                    .map(|entry| UnimportedDocSummary {
                                        id: entry.id.clone(),
                                        path: vault_relative_path(&vault, &entry.path),
                                        title: entry.title.clone(),
                                        reason: entry.reason.clone(),
                                    })
                                    .collect(),
                                errors: report
                                    .errors
                                    .iter()
                                    .map(|(path, message)| DocListError {
                                        path: vault_relative_path(&vault, path),
                                        message: message.clone(),
                                    })
                                    .collect(),
                            },
                            page: PageInfo::new(limit, offset, total),
                        })
                    }
                    ListKind::Issue | ListKind::Ready => {
                        args.reject_doc_side_params()?;
                        let (limit, offset) = args.window();
                        let machine: TypeMachine = vault
                            .type_machine()
                            .map_err(crate::tools::ToolError::rejection)?;
                        let status_filter = match args.status.as_deref() {
                            Some(status) => Some(
                                status
                                    .parse::<issue::IssueStatus>()
                                    // List failures ride the ONE envelope (an unknown
                                    // status is a tool-level failure, not bare prose).
                                    .map_err(crate::tools::ToolError::rejection)?,
                            ),
                            None => None,
                        };
                        // Same pipeline and semantics as the CLI `issue list`
                        // handler, single-sourced in core: filter (status ∧ type
                        // ∧ labels ∧ parent, the type validated loudly) → the
                        // derived readiness filter (kind: ready) → sort → the
                        // limit/offset window.
                        let mut issues = list_issues_on_disk(&vault)?;
                        issue::filter_issues(
                            &mut issues,
                            status_filter,
                            args.issue_type.as_deref(),
                            &args.label,
                            args.parent.as_deref(),
                            &machine,
                        )
                        .map_err(crate::tools::ToolError::rejection)?;
                        if args.kind == ListKind::Ready {
                            let readiness = readiness::gather(&vault)
                                .map_err(crate::tools::ToolError::rejection)?;
                            readiness.retain_ready(&mut issues);
                        }
                        let sort = args.sort.as_deref().unwrap_or("severity");
                        let declared = vault
                            .declared_enum_fields()
                            .map_err(crate::tools::ToolError::rejection)?;
                        issue::sort_issues(
                            &mut issues,
                            sort,
                            args.reverse.unwrap_or(false),
                            &declared,
                        )
                        .map_err(crate::tools::ToolError::rejection)?;
                        let total = issues.len();
                        let issues = unified::paginate(issues, Some(limit), offset)
                            .map_err(crate::tools::ToolError::rejection)?;
                        let pool = list_issues_with_archive(&vault)?;
                        let hierarchy = nask_core::hierarchy::build(&pool);
                        let rows: Vec<_> = issues
                            .iter()
                            .map(|issue| summarize_issue(issue, &machine, &hierarchy))
                            .collect();
                        let body = if args.kind == ListKind::Ready {
                            ListBody::Ready { issues: rows }
                        } else {
                            ListBody::Issue { issues: rows }
                        };
                        Ok(ListResult {
                            body,
                            page: PageInfo::new(limit, offset, total),
                        })
                    }
                }
            })
            .await
            .map_err(|join| crate::tools::blocking_join_error("list", &join))??;
        Ok(Json(result))
    }
}

/// Which listing the unified list tool serves. The values are stable wire identifiers — renames are breaking changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
pub enum ListKind {
    /// List docs under docs/.
    Doc,
    /// List issues under issues/.
    Issue,
    /// List the ready issues: the derived subset with no open blockers — a blocked_by target that resolves (live or closed-archived) to a non-closed issue. Readiness is derived at read time; closed, deleted, and unresolvable targets never block, and the issue-side filters compose.
    Ready,
}

/// Arguments for the unified `list` tool. Kind-scoped parameters are
/// rejected loudly on the wrong kind — never silently ignored.
//
// Stays dual-defined: the CLI list faces (`nask doc list` / `nask
// issue list`) are narrower at the parameter level — `offset` applies
// to both kinds here and exists on neither CLI face, the doc kind's
// `limit` is wire-only, and the CLI issue face's `--limit` defaults to
// all where this tool defaults to 20.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    /// Which listing to serve: doc, issue, or the derived ready queue (the issues with no open blockers).
    pub kind: ListKind,
    /// (kind: doc) Only docs of this type; unknown types error loudly.
    #[serde(default)]
    pub doc_type: Option<String>,
    /// (kind: issue) Only issues with this status (open, in_progress, review, needs_changes, fix, re_review, integrate, blocked, deferred, closed)
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub status: Option<String>,
    /// (kind: issue) Only issues of this type (a vault types: name; unknown types error loudly).
    #[serde(default)]
    pub issue_type: Option<String>,
    /// (kind: issue) Only the live children of this issue id. An id that names no issue, or one with no children, yields an empty list rather than an error.
    #[serde(default)]
    pub parent: Option<String>,
    /// (kind: issue) Sort column: id, severity, priority, status, created, updated (default: severity, highest impact first)
    #[serde(default)]
    pub sort: Option<String>,
    /// (kind: issue) Only issues carrying this label (a string or a list; matches any)
    #[serde(
        default,
        deserialize_with = "crate::tools::issues::deserialize_string_or_vec"
    )]
    pub label: Vec<String>,
    /// (kind: issue) Reverse the sort order
    #[serde(default)]
    pub reverse: Option<bool>,
    /// Maximum results (default 20; 0 is rejected)
    #[serde(default = "default_list_limit")]
    pub limit: usize,
    /// Skip this many results before limit (default 0)
    #[serde(default)]
    pub offset: Option<usize>,
}

/// The default `limit` of the unified `list` tool — the `search`
/// precedent, single-sourced on
/// [`nask_core::unified::DEFAULT_PAGE_LIMIT`] so both paginated read
/// surfaces share one constant (the served docs all promise
/// "default 20" and the wire must honor that by default, not run
/// unbounded).
const fn default_list_limit() -> usize {
    nask_core::unified::DEFAULT_PAGE_LIMIT
}

impl ListArgs {
    /// The resolved (limit, offset) window. `limit` already carries its
    /// default (the `search` precedent, 20) from deserialization; 0
    /// stays a loud [`nask_core::unified::PaginateError::LimitZero`].
    fn window(&self) -> (usize, usize) {
        (self.limit, self.offset.unwrap_or(0))
    }

    /// Loud rejection of the issue-side parameters on a `kind: doc`
    /// call (never a silent ignore).
    fn reject_issue_side_params(&self) -> Result<(), crate::tools::ToolError> {
        for (set, name) in [
            (self.status.is_some(), "status"),
            (self.issue_type.is_some(), "issue_type"),
            (self.parent.is_some(), "parent"),
            (self.sort.is_some(), "sort"),
            (!self.label.is_empty(), "label"),
            (self.reverse.is_some(), "reverse"),
        ] {
            if set {
                return Err(crate::tools::ToolError::rejection(format!(
                    "the {name} parameter does not apply to kind=doc listings — see the tool schema"
                )));
            }
        }
        Ok(())
    }

    /// Loud rejection of the doc-side parameters on a `kind: issue`
    /// call.
    fn reject_doc_side_params(&self) -> Result<(), crate::tools::ToolError> {
        if self.doc_type.is_some() {
            return Err(crate::tools::ToolError::rejection(
                "the doc_type parameter does not apply to kind=issue listings — see the tool schema",
            ));
        }
        Ok(())
    }
}
