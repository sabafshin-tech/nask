// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The ONE generic resource-lookup tool (`resource_get`): a single
//! always-listed tool fetching any `nask://` resource by URI.
//! Resources are invisible to many clients (VS Code agent mode, Claude
//! Desktop, Codex), so the agent itself has no read channel for them
//! there; tools are the universal client surface, so this tool is the
//! fallback read channel everywhere.
//!
//! Delegation contract: the handler composes the SAME single-source
//! read dispatch as `resources/read`
//! ([`nask_core::resources::read_resource_uri`]) — no parallel
//! implementation — so the tool response's content field is
//! byte-identical to the text `resources/read` returns. The caching
//! hints ride the structured content with the same values
//! the resource methods carry, gated on the negotiated protocol version
//! the same way.
//!
//! Dynamic exposure: capability-gated
//! suppression is legal only on session transports; on a stateless HTTP
//! path the tool must stay always-on with a per-connection invariant
//! tools/list (SEP-2567). Nask ships NO capability-based suppression —
//! the tool is always present regardless of client capabilities (pinned
//! by the invariance test); the explicit `tools:` config gate still
//! governs it like every other non-always-on tool.

use nask_api::ResourceGetResult;
use nask_core::resources;
use rmcp::{
    Json, RoleServer, handler::server::wrapper::Parameters, model::ProtocolVersion, schemars,
    service::RequestContext, tool, tool_router,
};
use serde::Deserialize;

use crate::NaskServer;

/// Arguments of the `resource_get` tool.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ResourceGetArgs {
    /// Resource URI to fetch: `nask://guide` (vault orientation +
    /// tool usage), `nask://schema` (the effective doc-type schema YAML),
    /// `nask://reference/op` (the unified edit tool's element-op
    /// reference), `nask://reference/query-dsl` (the search grammar),
    /// `nask://reference/doc-types` (the built-in doc-type catalog and override
    /// model), or `nask://template/docs/{name}` / `nask://template/issues/{name}`
    /// (rendered doc or issue template skeletons, e.g.
    /// `nask://template/docs/adr` and `nask://template/issues/epic`).
    pub uri: String,
}

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = resource_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Fetch any served nask:// resource by URI — the universal read
    /// channel for clients that cannot read MCP resources directly.
    #[tool(
        description = "Fetch any nask:// resource by URI; unknown URIs list the valid families. Wiki index: nask://guide.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn resource_get(
        &self,
        Parameters(args): Parameters<ResourceGetArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ResourceGetResult>, crate::tools::ToolError> {
        // Caching hints on the TOOL path gate on the negotiated
        // protocol version exactly like the resource methods — fields
        // stay `null` below 2026-07-28, never 0.
        let hints = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        // The vault-derived resource arms read the config, schema, and
        // templates (the static guide arms are `include_str!`): run the
        // read dispatch on the blocking pool.
        let vault = self.vault.clone();
        let uri = args.uri;
        let read_uri = uri.clone();
        let (content, caching) =
            tokio::task::spawn_blocking(move || resources::read_resource_uri(&vault, &read_uri))
                .await
                .map_err(|join| crate::tools::blocking_join_error("resource read", &join))?
                // Every tool-level failure rides the ONE envelope.
                .map_err(crate::tools::ToolError::rejection)?;
        Ok(Json(ResourceGetResult {
            uri,
            content,
            ttl_ms: hints.then_some(caching.ttl_ms()),
            cache_scope: hints.then(|| caching.cache_scope().to_string()),
        }))
    }
}
