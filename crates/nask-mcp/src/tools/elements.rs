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
        description = "List one element kind of a doc or issue (comment, codeblock, details, link, wikilink, related, supersedes, deps, subtask); items carry the indexes the write ops address; `item_id` selects one comment by id. Details: nask://reference/op.",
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
