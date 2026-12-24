// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Doc element read tools — the unified `elements` read and the
//! `comments` surface.
//!
//! The link/wikilink, block-elements, and relationships mutations are
//! the unified `edit` tool's typed element ops
//! (`crates/nask-core/src/element_ops.rs`); line surgery runs the same
//! route. The element views are served by the ONE
//! `elements(target, view, section?, limit?, offset?)` tool — the `map`
//! kind catalogue plus the six element kinds — over the shared scanners
//! through the core seam (`nask_core::unified::elements`). Section and
//! table reads are the `read` tool's `section`/`table` views.

use nask_core::unified::{CommentOp, ElementView, elements};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::NaskServer;

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = elements_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Read one element view of any doc/issue target.
    #[tool(
        description = "Read one view of a doc or issue's elements: map lists the supported views; codeblock and details items carry the 1-based indexes the codeblock_edit, codeblock_remove, details_edit, and details_remove ops use, plus the block's line range and byte offsets; link and wikilink items carry the indexes the link_edit, link_remove, wikilink_edit, and wikilink_remove ops use; subtask items carry the indexes the issue_update subtask op addresses; related entries are matched by the issue, doc, or uri target trio with related_remove, never by index. Details: nask://reference/op.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn elements(
        &self,
        Parameters(args): Parameters<ElementsArgs>,
    ) -> Result<Json<nask_core::unified::ElementsResult>, crate::tools::ToolError> {
        // The view resolves the target (a vault scan) and reads the
        // target file — blocking work on the blocking pool.
        let vault = self.vault.clone();
        let result = tokio::task::spawn_blocking(move || {
            let section: Vec<&str> = args.section.iter().map(String::as_str).collect();
            elements(
                &vault,
                &args.target,
                args.view,
                &section,
                args.limit,
                args.offset.unwrap_or(0),
            )
            // Read-only failures ride the ONE envelope too.
            .map_err(crate::tools::ToolError::rejection)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("elements", &join))??;
        Ok(Json(result))
    }

    /// The ONE comments surface for docs and issues.
    #[tool(
        description = "Read and write doc or issue comments. To read one comment by id, pass comment_id with op show: it returns that comment verbatim with its replies; do not enumerate to find one. op list enumerates the thread as an index (id, author, timestamp) with a limit/offset window; op add appends a comment (reply_to nests it under one), op update replaces an existing comment body. Details: nask://guide/editing.",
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
        // The mutating ops (`add`/`update`) are read-modify-write cycles:
        // hold the per-vault mutation lock across the whole call so a
        // concurrent tool call cannot write a stale snapshot over this
        // one. The read ops (`list`/`show`) only read the resolved target
        // and take no lock.
        let _guard = if matches!(args.op, CommentOp::Add | CommentOp::Update) {
            Some(self.mutation_lock.lock().await)
        } else {
            None
        };
        let vault = self.vault.clone();
        let target = args.target;
        let op = args.op;
        let comment_id = args.comment_id;
        let body = args.body;
        let reply_to = args.reply_to;
        let expect_version = args.expect_version;
        let limit = args.limit;
        let offset = args.offset.unwrap_or(0);
        let result = tokio::task::spawn_blocking(move || {
            nask_core::unified::comments(
                &vault,
                &target,
                op,
                comment_id.as_deref(),
                body.as_deref(),
                reply_to.as_deref(),
                expect_version.as_deref(),
                Some(limit),
                offset,
            )
            // Failures ride the ONE envelope shape.
            .map_err(crate::tools::ToolError::rejection)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("comments", &join))??;
        Ok(Json(result))
    }
}

/// Arguments of the `elements` tool: the view values are stable wire
/// identifiers — renames are breaking changes.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElementsArgs {
    /// Doc id/stem/path under docs/, or an issue id (live or archived).
    pub target: String,
    /// The view to serve: the `map` kind catalogue or one element kind.
    pub view: ElementView,
    /// Root-anchored heading path of the target section (link/wikilink
    /// views only).
    #[serde(default)]
    pub section: Vec<String>,
    /// Maximum items returned (default 20; 0 is rejected on every view;
    /// a positive window has no effect on the windowless `map`)
    #[serde(default = "default_elements_limit")]
    pub limit: usize,
    /// Skip this many items before applying `limit` (default 0; no
    /// effect on the windowless `map`)
    #[serde(default)]
    pub offset: Option<usize>,
}

/// The default `limit` of the `elements` tool — the `list`/`search`
/// precedent, single-sourced on
/// [`nask_core::unified::DEFAULT_PAGE_LIMIT`] so the paginated read
/// surfaces share one constant (the served docs promise "default 20",
/// and the wire honors it by default rather than running unbounded).
const fn default_elements_limit() -> usize {
    nask_core::unified::DEFAULT_PAGE_LIMIT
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
    /// Expect-version token for the target's current bytes. Optional
    /// on `add` (without a token the write proceeds safely on its own;
    /// a supplied token is still enforced) and required on `update` —
    /// an absent token where the operation requires one is the typed
    /// `precondition_required` outcome, never a transport error. The
    /// read ops (`list`/`show`) ignore it.
    #[serde(default)]
    pub expect_version: Option<String>,
    /// Maximum index entries returned by `list`, replies included
    /// (default 20; 0 is rejected on every op; the single-comment ops
    /// carry no window).
    #[serde(default = "default_comments_limit")]
    pub limit: usize,
    /// Skip this many index entries (replies included) before applying
    /// `limit` (default 0; `list` only).
    #[serde(default)]
    pub offset: Option<usize>,
}

/// The default `limit` of the `comments` tool — the shared paginated
/// read-surface constant, so the window default cannot drift between
/// the list, elements, and comments surfaces.
const fn default_comments_limit() -> usize {
    nask_core::unified::DEFAULT_PAGE_LIMIT
}

#[cfg(test)]
mod lock_tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]
    use super::*;
    use nask_core::vault::Vault;
    use std::time::Duration;

    /// The read ops (`list`/`show`) are pure reads and must not serialise
    /// on the per-vault mutation lock. While the lock is held, a spawned
    /// `comments {op: list}` must still complete; only the mutating ops
    /// (`add`/`update`) take the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn comments_read_ops_do_not_park_on_the_mutation_lock() -> anyhow::Result<()> {
        let root = nask_core::test_support::scratch_path(format!(
            "nask-mcp-comments-read-lock-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let server =
            crate::NaskServer::with_vault(Vault::init(&root, "TEST")?).expect("server with vault");
        let doc = nask_core::doc::create_doc_with_fields(
            &server.vault,
            "doc",
            "Comment host",
            None,
            None,
            &[],
        )
        .expect("doc created");
        let doc_id = doc.field_str("id").expect("doc id").clone();

        // Hold the per-vault mutation lock for the observation window: a
        // read op must not park on it.
        let guard = server.mutation_lock.lock().await;
        let server_for_read = server.clone();
        let handle = tokio::spawn(async move {
            server_for_read
                .comments(Parameters(CommentsArgs {
                    target: doc_id,
                    op: CommentOp::List,
                    comment_id: None,
                    body: None,
                    reply_to: None,
                    expect_version: None,
                    limit: nask_core::unified::DEFAULT_PAGE_LIMIT,
                    offset: None,
                }))
                .await
        });

        let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("comments list must not park on the mutation lock");
        let result = outcome.expect("comments task joins");
        assert!(
            result.is_ok(),
            "comments list must succeed while the mutation lock is held: {:?}",
            result.as_ref().err()
        );
        drop(guard);
        Ok(())
    }
}
