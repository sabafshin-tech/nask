// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Transport/lifecycle side of the Nask MCP server: the `ServerHandler`
//! impl (capabilities, gating overrides, resources), template resource
//! enumeration, and the stdio entrypoints. The `NaskServer` type lives
//! at the crate root so its private fields remain visible to the tool
//! modules.

use nask_core::{
    archive, doc, doctor::DoctorArea, graph::vault_relative_path, issue, resources,
    template::TemplateSide, vault::Vault,
};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    model::{
        Annotations, CacheScope, CallToolRequestParams, CallToolResponse, CompleteRequestParams,
        CompleteResult, CompletionInfo, Implementation, ListResourceTemplatesResult,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
        ResourceContents, ResourceTemplate, ResultType, Role, ServerCapabilities, ServerConfig,
        Tool,
    },
    prompt_handler,
    service::RequestContext,
    tool_handler,
};
use serde_json::json;

use crate::{
    ALWAYS_ENABLED, NaskServer,
    tools::prompts::{FINDING_SEVERITIES, LINK_RELATIONS, SEARCH_SCOPES},
};

/// The advertised doc-side template URI — the `name` variable completes
/// with this vault's live doc template names.
const DOC_TEMPLATE_URI: &str = "nask://template/docs/{name}";
/// The advertised issue-side template URI — the `name` variable
/// completes with this vault's live issue template names.
const ISSUE_TEMPLATE_URI: &str = "nask://template/issues/{name}";

#[tool_handler(router = self.tool_router)]
#[prompt_handler(router = self.prompt_router)]
#[expect(
    clippy::unused_async_trait_impl,
    reason = "the ServerHandler handlers return futures; the handwritten list_resource_templates and the macro-generated list_prompts delegate with no await point, and their shape is fixed by the trait and the prompt handler macro"
)]
impl ServerHandler for NaskServer {
    /// Override `list_tools` to apply tool gating (per-client), hot-reload,
    /// and fire `notifications/tools/list_changed` when the filter changes.
    /// The `#[tool_handler]` macro detects this manual method and skips
    /// generating its own.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // Capture the peer for out-of-request notification delivery.
        {
            let mut guard = self.peer.lock().await;
            if guard.is_none() {
                *guard = Some(context.peer.clone());
            }
        }

        // Extract client identity for per-client config.
        let client_id = Self::client_id_from_ctx(&context);

        // Hot-reload: check if nask.yaml changed since last read.
        let filter_changed = self.maybe_reload_filter();

        // Fire listChanged notification when hot-reload alters the filter.
        if filter_changed {
            let peer_guard = self.peer.lock().await;
            if let Some(ref peer) = *peer_guard
                && let Err(e) = peer.notify_tool_list_changed().await
            {
                tracing::warn!("failed to send tools/list_changed notification: {e}");
            }
        }

        let supports_cache_hints = Self::supports_cache_hints(&context);

        let filter = self
            .tool_filter
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let tools: Vec<Tool> = self
            .tool_router
            .list_all()
            .into_iter()
            .filter(|tool| {
                ALWAYS_ENABLED.contains(&tool.name.as_ref())
                    || filter.is_enabled(&tool.name, client_id.as_deref())
            })
            .collect();

        Ok(ListToolsResult {
            result_type: Some(ResultType::COMPLETE),
            tools,
            meta: None,
            next_cursor: None,
            ttl_ms: supports_cache_hints.then_some(0),
            cache_scope: supports_cache_hints.then_some(CacheScope::Public),
        })
    }

    /// Override `call_tool` to reject disabled tools (per-client) before dispatch.
    /// The `#[tool_handler]` macro detects this manual method and skips
    /// generating its own.
    ///
    /// The content policy's per-call `full_payload` escape hatch is
    /// consumed here — the shared result boundary: the raw argument is
    /// read (and stripped, so no handler's args need to declare it) and
    /// the completed response passes through the `content_policy`
    /// boundary once.
    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let client_id = Self::client_id_from_ctx(&context);
        if !self.is_tool_enabled(&request.name, client_id.as_deref()) {
            // A gated tool must not masquerade as an unknown one —
            // name the gating config and the recovery pointer
            // (mirroring the CLI wording) while keeping the -32602 wire
            // error class; the data payload carries the structured
            // gating state for machine consumers.
            return Err(McpError::invalid_params(
                format!(
                    "tool {} is disabled by the vault's tools config; \
                     remove the gate in .nask/nask.yaml to enable it",
                    request.name
                ),
                Some(json!({
                    "tool": request.name,
                    "gated": true,
                    "config": "tools",
                })),
            ));
        }

        let full_payload = request
            .arguments
            .as_mut()
            .and_then(|arguments| arguments.remove(crate::content_policy::FULL_PAYLOAD_ARG))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let response = self.tool_router.call(tcc).await?;
        Ok(crate::content_policy::apply_content_policy(
            response,
            full_payload,
        ))
    }

    /// Override `get_tool` to reject disabled tools.
    ///
    /// Note: `get_tool` has no `RequestContext`, so per-client config
    /// cannot be resolved here — the default (non-client-specific)
    /// config is used. Per-client gating is enforced at `list_tools`
    /// and `call_tool` where the client identity is available.
    /// The `#[tool_handler]` macro detects this manual method and skips
    /// generating its own.
    fn get_tool(&self, name: &str) -> Option<Tool> {
        if !self.is_tool_enabled(name, None) {
            return None;
        }
        self.tool_router.get(name).cloned()
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .enable_completions()
                .build(),
        )
        .with_server_info(Implementation::new("nask", env!("CARGO_PKG_VERSION")))
        .with_protocol_version(ProtocolVersion::V_2026_07_28)
        // Task-oriented front-door instructions, zero tool-inventory
        // enumeration — the harness already lists the tools; the field
        // carries workflow order, the prompt-versus-tool rule, close and
        // validation steps, failure recovery, and token economy, pointing
        // at the nask://guide resource for depth. The text is static (no
        // per-vault templating); the vault root is one `vault_info` call
        // away. Reaches both protocol eras: the 2026-07-28
        // `server/discover` copies the field via
        // `DiscoverResult::from_server_info`.
        .with_instructions(nask_core::resources::INSTRUCTIONS.trim())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        // The listing assembly is shared with the surface-eval resources
        // census: the measured listing IS the served listing, never a
        // shadow. Per the 2026-07-28 caching spec (SEP-2549), the
        // listing is vault-derived (the template names reflect this
        // vault's config and shadows), so it caches per-recipient and
        // expires quickly.
        // The listing assembly reads the config and the template
        // directories — blocking work on the blocking pool.
        let vault = self.vault.clone();
        let resources = tokio::task::spawn_blocking(move || resource_listing(&vault))
            .await
            .map_err(|join| crate::blocking_join_mcp_error("resource listing", &join))??;
        Ok(ListResourcesResult {
            resources,
            ttl_ms: Self::supports_cache_hints(&context).then_some(TTL_VAULT_DERIVED_MS),
            cache_scope: Self::supports_cache_hints(&context).then_some(CacheScope::Private),
            ..Default::default()
        })
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        // The template listing derives from the vault
        // (disabled filters + user shadows) — vault-derived caching.
        // The two side-scoped descriptors are fixed in docs-then-issues
        // order; concrete names are per-vault and belong to the listing.
        let templates = [
            (DOC_TEMPLATE_URI, TemplateSide::Docs),
            (ISSUE_TEMPLATE_URI, TemplateSide::Issues),
        ]
        .into_iter()
        .map(|(uri_template, side)| {
            ResourceTemplate::new(uri_template, side.resource_label())
                .with_description(side.resource_description())
        })
        .collect();
        Ok(ListResourceTemplatesResult {
            resource_templates: templates,
            ttl_ms: Self::supports_cache_hints(&context).then_some(TTL_VAULT_DERIVED_MS),
            cache_scope: Self::supports_cache_hints(&context).then_some(CacheScope::Private),
            ..Default::default()
        })
    }

    /// Answer `completion/complete` for resource and prompt references.
    ///
    /// Each advertised template's `name` variable completes to that
    /// side's live template names (built-ins minus the disabled set
    /// plus that side's user shadows); any other `nask://template/...`
    /// reference completes to nothing, and every other `nask://`
    /// reference completes against the served resource URIs, so page
    /// names complete too. A prompt reference completes a known
    /// argument from its source: live vault values for the issue-id
    /// arguments, `create_issue.issue_type`, `import_docs.doc_type`, and
    /// `import_docs.path`; live record references beside closed-archive
    /// issue ids for `link_records.source` and `link_records.target`;
    /// live record references for `repair_vault.path`; and the fixed value
    /// sets behind `file_finding.severity`, `link_records.relation`,
    /// `search_vault.scope`, and `repair_vault.area`. An unknown prompt
    /// name, an unknown argument name, or an argument with no source
    /// completes to nothing. Values are prefix-filtered by the client's
    /// partial input and capped at the protocol's 100-value maximum.
    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, McpError> {
        // The completion values derive from the vault (template names,
        // the resource listing, live issues and docs, the closed
        // archive, configured types) — blocking work on the blocking
        // pool.
        let vault = self.vault.clone();
        let info = tokio::task::spawn_blocking(move || completion_info_for(&vault, &request))
            .await
            .map_err(|join| crate::blocking_join_mcp_error("completion", &join))??;
        Ok(CompleteResult::new(info))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri;
        // The read arms are single-sourced in core
        // (`resources::read_resource_uri`) — the exact dispatch the
        // `resource_get` tool and the CLI `resource get` command
        // compose, so one URI serves byte-identical content through
        // every channel (no parallel implementation to drift). The
        // vault-derived arms read the config, schema, and templates:
        // blocking work on the blocking pool.
        let vault = self.vault.clone();
        let uri_label = uri.clone();
        let read_uri = uri.clone();
        let (text, caching) =
            tokio::task::spawn_blocking(move || resources::read_resource_uri(&vault, &read_uri))
                .await
                .map_err(|join| crate::blocking_join_mcp_error("resource read", &join))?
                .map_err(|error| match &error {
                    // Unknown families, empty template names, and unknown
                    // template names carry the URI as the protocol error
                    // data; everything else maps with no data — the same
                    // wire shape the hand-written arms had (only the
                    // messages are now shared).
                    resources::ResourceReadError::Unknown { .. }
                    | resources::ResourceReadError::EmptyTemplateName
                    | resources::ResourceReadError::UnknownTemplate { .. } => {
                        McpError::invalid_params(
                            error.to_string(),
                            Some(json!({ "uri": uri_label })),
                        )
                    }
                    _ => McpError::invalid_params(error.to_string(), None),
                })?;
        // Per the 2026-07-28 caching spec (SEP-2549): every read
        // result carries ttlMs + cacheScope — static bundled references
        // cache long and public (identical for every recipient);
        // vault-derived results (schema, templates) cache briefly and
        // privately. The hints only ride 2026-07-28+ negotiations, the
        // same gate tools/list applies.
        let hints = Self::supports_cache_hints(&context);
        let cache_scope = match caching {
            resources::ResourceCaching::Static => CacheScope::Public,
            resources::ResourceCaching::VaultDerived => CacheScope::Private,
        };
        Ok(read_resource_with_hints(
            vec![ResourceContents::text(text, uri)],
            hints,
            caching.ttl_ms(),
            cache_scope,
        )
        .into())
    }
}

/// The ttlMs hint (milliseconds) for the VAULT-DERIVED results (the
/// effective schema, the template resources, and both listings): they
/// reflect this vault's config and shadows, so they cache briefly and
/// per-recipient. Aliased from the core decision table
/// ([`resources::ResourceCaching`]) so the values
/// stay single-sourced across frontends.
const TTL_VAULT_DERIVED_MS: u64 = resources::ResourceCaching::VaultDerived.ttl_ms();

impl NaskServer {
    /// Whether the negotiated protocol version understands the
    /// 2026-07-28 caching hints (`ttlMs`/`cacheScope`) — the same gate
    /// `list_tools` applies before setting its own hints.
    fn supports_cache_hints(context: &RequestContext<RoleServer>) -> bool {
        context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
    }
}

/// The completion values for one request: resource references complete as
/// `resource_completion_values` describes, and prompt references complete
/// a known argument from its vault source or fixed value set. Values
/// are prefix-filtered by the partial value and capped at the protocol's
/// 100-value maximum. A free function (not a method) so the blocking pool
/// can own it — the values derive from vault reads.
fn completion_info_for(
    vault: &Vault,
    request: &CompleteRequestParams,
) -> Result<CompletionInfo, McpError> {
    let values = if let Some(uri_template) = request.r#ref.as_resource_uri() {
        resource_completion_values(vault, uri_template, &request.argument.name)?
    } else if let Some(prompt_name) = request.r#ref.as_prompt_name() {
        prompt_argument_values(vault, prompt_name, &request.argument.name)?
    } else {
        Vec::new()
    };
    completion_info(values, request.argument.value.as_str())
}

/// The candidate values for one resource reference: each advertised
/// template reference's `name` variable completes with that side's live
/// template names (built-ins minus the disabled set plus that side's user
/// shadows); any other `nask://template/...` reference completes to
/// nothing; every other `nask://` reference completes with the served
/// resource URIs, so page names complete too. Non-`nask://` references and
/// non-`name` template arguments complete to nothing.
fn resource_completion_values(
    vault: &Vault,
    uri_template: &str,
    argument_name: &str,
) -> Result<Vec<String>, McpError> {
    if !uri_template.starts_with("nask://") {
        return Ok(Vec::new());
    }
    let advertised_side = match uri_template {
        DOC_TEMPLATE_URI => Some(TemplateSide::Docs),
        ISSUE_TEMPLATE_URI => Some(TemplateSide::Issues),
        _ => None,
    };
    if let Some(side) = advertised_side {
        if argument_name != "name" {
            return Ok(Vec::new());
        }
        resources::template_resource_names(vault, side)
            .map_err(|error| McpError::invalid_params(format!("templates: {error}"), None))
    } else if uri_template.starts_with("nask://template/") {
        Ok(Vec::new())
    } else {
        Ok(resource_listing(vault)?
            .into_iter()
            .map(|resource| resource.uri)
            .collect())
    }
}

/// What a completable prompt argument draws its values from.
#[derive(Clone, Copy)]
enum CompletionSource {
    /// Live issue ids.
    IssueIds,
    /// Live issue ids beside live doc paths and frontmatter ids.
    RecordReferences,
    /// Live record references beside closed-archive issue ids.
    LinkRecordReferences,
    /// The vault's configured issue types.
    IssueTypes,
    /// The effective schema's doc types.
    DocTypes,
    /// Importable Markdown paths under the vault.
    ImportPaths,
    /// The fixed severity vocabulary of `file_finding`.
    FindingSeverities,
    /// The fixed relation vocabulary of `link_records`.
    LinkRelations,
    /// The fixed search-scope vocabulary of `search_vault`.
    SearchScopes,
    /// The doctor repair areas in catalogue order.
    DoctorAreas,
}

/// The source for one prompt argument, when the argument has one.
fn prompt_argument_source(prompt_name: &str, argument_name: &str) -> Option<CompletionSource> {
    match (prompt_name, argument_name) {
        ("triage_issue" | "plan_work" | "review_issue", "issue_id") => {
            Some(CompletionSource::IssueIds)
        }
        ("link_records", "source" | "target") => Some(CompletionSource::LinkRecordReferences),
        ("repair_vault", "path") => Some(CompletionSource::RecordReferences),
        ("create_issue", "issue_type") => Some(CompletionSource::IssueTypes),
        ("import_docs", "doc_type") => Some(CompletionSource::DocTypes),
        ("import_docs", "path") => Some(CompletionSource::ImportPaths),
        ("file_finding", "severity") => Some(CompletionSource::FindingSeverities),
        ("link_records", "relation") => Some(CompletionSource::LinkRelations),
        ("search_vault", "scope") => Some(CompletionSource::SearchScopes),
        ("repair_vault", "area") => Some(CompletionSource::DoctorAreas),
        _ => None,
    }
}

/// The candidate values for one prompt argument: known arguments complete
/// from their live vault source or fixed value set, and an unknown prompt
/// or argument, or an argument with no source, completes to nothing.
fn prompt_argument_values(
    vault: &Vault,
    prompt_name: &str,
    argument_name: &str,
) -> Result<Vec<String>, McpError> {
    let Some(source) = prompt_argument_source(prompt_name, argument_name) else {
        return Ok(Vec::new());
    };
    let values = match source {
        CompletionSource::IssueIds => sorted(live_issue_ids(vault)?),
        CompletionSource::RecordReferences => sorted(live_record_references(vault)?),
        CompletionSource::LinkRecordReferences => sorted(link_record_references(vault)?),
        CompletionSource::IssueTypes => sorted(
            vault
                .type_machine()
                .map_err(|error| completion_source_error("issue types", &error))?
                .valid_types(),
        ),
        CompletionSource::DocTypes => sorted(
            doc::load_schema(vault)
                .map_err(|error| completion_source_error("doc types", &error))?
                .doc_types
                .into_keys()
                .collect(),
        ),
        CompletionSource::ImportPaths => sorted(
            doc::import_candidates(vault)
                .map_err(|error| completion_source_error("import paths", &error))?,
        ),
        CompletionSource::FindingSeverities => constants(FINDING_SEVERITIES.as_slice()),
        CompletionSource::LinkRelations => constants(LINK_RELATIONS.as_slice()),
        CompletionSource::SearchScopes => constants(SEARCH_SCOPES.as_slice()),
        CompletionSource::DoctorAreas => DoctorArea::ALL
            .iter()
            .map(|area| area.wire_name().to_string())
            .collect(),
    };
    Ok(values)
}

/// Sort and deduplicate live-derived candidate values.
fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort_unstable();
    values.dedup();
    values
}

/// The fixed value set in its canonical order.
fn constants(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// The live issue ids, in the issue listing's file-path order.
fn live_issue_ids(vault: &Vault) -> Result<Vec<String>, McpError> {
    let issues =
        issue::list_issues(vault).map_err(|error| completion_source_error("issues", &error))?;
    Ok(issues.into_iter().map(|issue| issue.id).collect())
}

/// The live record references: issue ids, doc vault-relative paths, and
/// doc frontmatter ids (a registered file carries no frontmatter id).
fn live_record_references(vault: &Vault) -> Result<Vec<String>, McpError> {
    let mut values = live_issue_ids(vault)?;
    let register = doc::DocRegister::load(vault);
    let report = doc::list_docs_with_register(vault, &register, None)
        .map_err(|error| completion_source_error("docs", &error))?;
    for document in &report.docs {
        values.push(vault_relative_path(vault, &document.path));
        if let Some(id) = register.reported_id(document) {
            values.push(id);
        }
    }
    Ok(values)
}

/// The link-record references: the live record references beside the
/// closed archive's issue ids. Trash records stay out of completion.
fn link_record_references(vault: &Vault) -> Result<Vec<String>, McpError> {
    let mut values = live_record_references(vault)?;
    let archived = archive::closed_effective_records(vault)
        .map_err(|error| completion_source_error("closed archive", &error))?;
    values.extend(archived.into_iter().map(|issue| issue.id));
    Ok(values)
}

/// Map a vault read failure onto the protocol error channel.
fn completion_source_error(source: &str, error: &impl std::fmt::Display) -> McpError {
    McpError::internal_error(format!("completion {source} lookup failed: {error}"), None)
}

/// Prefix-filter the candidate values by the client's partial input, cap
/// them at the protocol's 100-value maximum, and build the completion
/// payload (paginated when the cap truncated the set).
fn completion_info(
    values: impl IntoIterator<Item = String>,
    partial: &str,
) -> Result<CompletionInfo, McpError> {
    let mut values: Vec<String> = values
        .into_iter()
        .filter(|value| value.starts_with(partial))
        .collect();
    let total = values.len();
    let truncated = total > CompletionInfo::MAX_VALUES;
    values.truncate(CompletionInfo::MAX_VALUES);
    let cap_error = |error: String| McpError::internal_error(error, None);
    if truncated {
        let total = u32::try_from(total).unwrap_or(u32::MAX);
        CompletionInfo::with_pagination(values, Some(total), true).map_err(cap_error)
    } else {
        CompletionInfo::with_all_values(values).map_err(cap_error)
    }
}

/// Build a `ReadResourceResult` with the caching hints applied (omitted
/// entirely on pre-2026-07-28 negotiations — the field stays `None`,
/// never `0`).
fn read_resource_with_hints(
    contents: Vec<ResourceContents>,
    hints: bool,
    ttl_ms: u64,
    cache_scope: CacheScope,
) -> ReadResourceResult {
    let result = ReadResourceResult::new(contents);
    if hints {
        result.with_ttl_ms(ttl_ms).with_cache_scope(cache_scope)
    } else {
        result
    }
}

/// The full resource listing for a vault, mapped from the core listing
/// assembly ([`nask_core::resources::resource_listing`] — the same
/// entries the CLI `vault resources list` porcelain serves): the
/// effective schema, one entry per page-registry row, and one entry per
/// enabled/visible template name. The `list_resources` handler composes
/// this function, and the surface-eval resources census measures it
/// directly — the measured listing IS the served listing, never a
/// shadow.
///
/// # Errors
///
/// [`McpError`] when the `disabled_templates:` config block is malformed
/// (the same loud config error the handler returns).
pub fn resource_listing(vault: &Vault) -> Result<Vec<Resource>, McpError> {
    let entries = resources::resource_listing(vault)
        // Typed at the protocol boundary: the resources/list
        // channel is protocol-level (rmcp resource semantics), so the
        // config error surfaces as an McpError — never a bare String.
        .map_err(|error| McpError::invalid_params(format!("templates: {error}"), None))?;
    Ok(entries.into_iter().map(resource_from_entry).collect())
}

/// Map one core listing entry to the protocol resource shape: every
/// entry carries a display title and MIME type; the registry pages add
/// audience/priority annotations (the entry audience as protocol roles,
/// the order key scaled into the `0.0..=1.0` attention range).
fn resource_from_entry(entry: resources::ResourceEntry) -> Resource {
    let roles = entry.audience_roles();
    let priority = entry.scaled_priority();
    let mut resource = Resource::new(entry.uri, entry.name)
        .with_title(entry.title)
        .with_mime_type(entry.mime_type)
        .with_description(entry.description);
    if let Some(roles) = roles {
        let mut annotations = Annotations::default();
        annotations.audience = Some(
            roles
                .into_iter()
                .map(|role| match role {
                    "user" => Role::User,
                    _ => Role::Assistant,
                })
                .collect(),
        );
        annotations.priority = priority;
        resource = resource.with_annotations(annotations);
    }
    resource
}

/// Run the stdio MCP server (used by `nask mcp`).
///
/// The `RunningService` returned by `serve()` must be awaited via
/// `waiting()` (Finding 9) or the server exits immediately.
///
/// # Errors
///
/// [`anyhow::Error`] when the server cannot be constructed or the rmcp
/// stdio transport fails to serve or shut down cleanly.
pub async fn run_stdio_async() -> anyhow::Result<()> {
    let server = NaskServer::new()?;
    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// Blocking entrypoint for the `nask mcp` subcommand.
///
/// # Errors
///
/// [`anyhow::Error`] when the tokio runtime cannot be built or when
/// [`run_stdio_async`] fails.
pub fn run_stdio() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_stdio_async())
}
