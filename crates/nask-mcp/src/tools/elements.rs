// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Doc element read tools — the unified `list_elements` read.
//!
//! The link/wikilink, block-elements, and relationships mutations are
//! the unified `edit` tool's typed element ops
//! (`crates/nask-core/src/element_ops.rs`); line surgery runs the same
//! route. The eleven element list reads are served by the ONE
//! `list_elements(target, element, section?)` tool — the per-element
//! listing runs over the shared scanners through the core seam
//! (`nask_core::unified::list_elements`). Section and table reads are
//! the `read` tool's `section`/`table` views.

use nask_core::unified::{ListElement, list_elements};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::NaskServer;

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = elements_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// List one element kind of any doc/issue target.
    #[tool(
        description = "List one element kind of a doc or issue (comment, codeblock, details, link, wikilink, related, supersedes, deps, subtask); items carry the indexes the write ops address; item_id selects one comment by id. The comment kind is the enumeration alias of the comments tool, which also writes. Details: nask://reference/op.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn list_elements(
        &self,
        Parameters(args): Parameters<ListElementsArgs>,
    ) -> Result<Json<nask_core::unified::ListElementsResult>, crate::tools::ToolError> {
        // The listing resolves the target (a vault scan) and reads the
        // target file — blocking work on the blocking pool.
        let vault = self.vault.clone();
        let result = tokio::task::spawn_blocking(move || {
            let section: Vec<&str> = args.section.iter().map(String::as_str).collect();
            list_elements(
                &vault,
                &args.target,
                args.element,
                &section,
                args.item_id.as_deref(),
            )
            // Read-only failures ride the ONE envelope too.
            .map_err(crate::tools::ToolError::rejection)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("list elements", &join))??;
        Ok(Json(result))
    }

    /// The ONE comments surface for docs and issues.
    #[tool(
        description = "Read and write doc or issue comments. To read one comment by id, pass comment_id with op show: it returns that comment verbatim with its replies; do not enumerate to find one. op list enumerates the thread, op add appends a comment (reply_to nests it under one), op update replaces an existing comment body. Details: nask://guide/editing.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn comments(
        &self,
        Parameters(args): Parameters<CommentsArgs>,
    ) -> Result<Json<nask_core::unified::CommentsResult>, crate::tools::ToolError> {
        // The mutating ops are read-modify-write cycles: hold the
        // per-vault mutation lock across the whole call so a concurrent
        // tool call cannot write a stale snapshot over this one.
        let _guard = self.mutation_lock.lock().await;
        let vault = self.vault.clone();
        let target = args.target;
        let op = args.op;
        let comment_id = args.comment_id;
        let body = args.body;
        let reply_to = args.reply_to;
        let expect_version = args.expect_version;
        let result = tokio::task::spawn_blocking(move || {
            nask_core::unified::comments(
                &vault,
                &target,
                op,
                comment_id.as_deref(),
                body.as_deref(),
                reply_to.as_deref(),
                expect_version.as_deref(),
            )
            // Failures ride the ONE envelope shape.
            .map_err(crate::tools::ToolError::rejection)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("comments", &join))??;
        Ok(Json(result))
    }
}

/// Arguments of the `list_elements` tool: the element enum values are
/// stable wire identifiers — renames are breaking changes.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListElementsArgs {
    /// Doc id/stem/path under docs/, or an issue id (live or archived).
    pub target: String,
    /// The element kind to list.
    pub element: ListElement,
    /// Root-anchored heading path of the target section (link/wikilink
    /// listings only).
    #[serde(default)]
    pub section: Vec<String>,
    /// Select one comment by its id (e.g. `c1`; a reply is `c1-r1`): the
    /// result carries just that item — a top-level comment with its
    /// reply subtree, or the reply itself. Applies to the comment
    /// element only; an unknown id rejects loudly naming the target,
    /// the id, and the thread's comment count.
    #[serde(default)]
    pub item_id: Option<String>,
}

/// Arguments of the `comments` tool: the one comments surface for docs
/// and issues. The op values are stable wire identifiers — renames are
/// breaking changes.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentsArgs {
    /// Doc id/stem/path under docs/, or an issue id (live or archived).
    pub target: String,
    /// The op to run: list, show, add, update.
    pub op: nask_core::unified::CommentOp,
    /// The comment id (`c1`, `c2`, ...; a reply is `c1-r1`) — required
    /// for show and update; the id scheme is per-target and stable.
    #[serde(default)]
    pub comment_id: Option<String>,
    /// The comment body (free text; may span lines) — required for add
    /// and update.
    #[serde(default)]
    pub body: Option<String>,
    /// Reply to an existing top-level comment id (e.g. `c1`); replies
    /// nest one level deep. `add` only.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// Expect-version token for the target's current bytes. Optional:
    /// without a token a supplied-token-free call proceeds safely on its
    /// own bytes; if you supply one it is enforced, so a stale token is
    /// rejected loudly.
    #[serde(default)]
    pub expect_version: Option<String>,
}
