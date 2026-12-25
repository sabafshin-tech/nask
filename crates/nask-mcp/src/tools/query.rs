//! Retrieval tool: the whole-vault `search` whose `scope` param selects
//! the docs corpus, the issues corpus, or both.
//!
//! The DSL grammar reference lives in the static `nask://reference/query-dsl`
//! resource — the tool description carries the query shape summary
//! (field filters, quoted phrases, scopes) and the resource pointer, while
//! the `limit` parameter documents the default and the zero-size-page
//! rejection.

use nask_api::{QueryHit, QueryResult};
use nask_core::index;
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::NaskServer;

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = query_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Ranked DSL search over the vault; `scope` picks the corpus
    /// (all = docs + issues, docs = the retired `doc_query`, issues =
    /// the retired `issue_query`).
    #[tool(
        description = "Ranked DSL search over the whole vault: docs and issues, field filters (type:, status:, links:, code:), quoted phrases, scopes. Details: nask://reference/query-dsl.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn search(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<Json<QueryResult>, crate::tools::ToolError> {
        // Loud zero-size-page rejection: tantivy's
        // `TopDocs::with_limit(0)` PANICS ("Limit must be greater than
        // 0"), which kills the request task and strands the client's
        // pending call. The CLI rejects the same input early ("limit
        // must be >= 1"); the wire does the same, riding the ONE
        // envelope. Guards BEFORE the index opens.
        if args.limit == 0 {
            return Err(crate::tools::ToolError::rejection(
                "limit must be >= 1 (0 requests a zero-size page)",
            ));
        }
        // Single-flight refresh: a stale-path refresh
        // rebuilds under the per-vault index lock (one rebuild per
        // fan-out) and maps any residual lock failure to an
        // agent-readable retry message — raw engine noise never rides
        // the wire. The probe and rebuild are bridged.
        // The stale path hands back the index guard: it stays held
        // across the open+query below, so the next waiter's rebuild
        // cannot replace the index directory under an open reader
        // (the residual window the bridged hop widened); the fresh path
        // returns no guard and reads stay concurrent.
        let guard = self.refresh_index_for_search().await?;
        // The open + query are blocking work (tantivy directory open,
        // reader warm-up, the search itself): run them on the blocking
        // pool. The open sits OUTSIDE the flock (the residual
        // cross-process remove-dir→create window): its
        // residual failures — lock-class or corrupted-in-window reads —
        // map through the same refresh-shaped route, so the
        // wire never carries raw engine noise here either.
        let vault = self.vault.clone();
        let query_text = args.query;
        let scope = args.scope;
        let limit = args.limit;
        let result = tokio::task::spawn_blocking(move || {
            let index = index::Index::open(&vault)
                .map_err(crate::map_index_refresh_error)
                .map_err(crate::tools::ToolError::rejection)?
                .ok_or_else(|| {
                    crate::tools::ToolError::rejection(
                        "index is not built (run nask vault index rebuild)",
                    )
                })?;

            // Parse DSL → AST → tantivy Query.
            let expr = nask_core::query::parse_query(&query_text)
                .map_err(crate::tools::ToolError::rejection)?;
            let user_query =
                nask_core::query::compile_query(&expr, &index.tantivy_index, &index.fields)
                    .map_err(crate::tools::ToolError::rejection)?;

            // Scope routing: the corpus discriminator rides a separate
            // boolean clause — MustNot an `issue` doc_type for the docs
            // corpus, Must an `issue` doc_type for the issues corpus;
            // `all` runs the user query unscoped.
            let scoped: Box<dyn tantivy::query::Query> = match scope {
                SearchScope::All => Box::new(user_query),
                SearchScope::Docs => Box::new(tantivy::query::BooleanQuery::new(vec![
                    (tantivy::query::Occur::Must, user_query),
                    (
                        tantivy::query::Occur::MustNot,
                        Box::new(tantivy::query::TermQuery::new(
                            tantivy::Term::from_field_text(index.fields.doc_type, "issue"),
                            tantivy::schema::IndexRecordOption::Basic,
                        )),
                    ),
                ])),
                SearchScope::Issues => Box::new(tantivy::query::BooleanQuery::new(vec![
                    (tantivy::query::Occur::Must, user_query),
                    (
                        tantivy::query::Occur::Must,
                        Box::new(tantivy::query::TermQuery::new(
                            tantivy::Term::from_field_text(index.fields.doc_type, "issue"),
                            tantivy::schema::IndexRecordOption::Basic,
                        )),
                    ),
                ])),
            };

            let reader = index
                .tantivy_index
                .reader()
                .map_err(crate::tools::ToolError::rejection)?;
            let searcher = reader.searcher();
            let (top, total) = searcher
                .search(
                    &scoped,
                    &(
                        tantivy::collector::TopDocs::with_limit(limit).order_by_score(),
                        tantivy::collector::Count,
                    ),
                )
                .map_err(crate::tools::ToolError::rejection)?;
            let mut hits = Vec::with_capacity(top.len());
            for (_score, doc_address) in top {
                let doc: tantivy::TantivyDocument = searcher
                    .doc(doc_address)
                    .map_err(crate::tools::ToolError::rejection)?;
                hits.push(QueryHit {
                    path: mcp_stored_str(&doc, index.fields.path),
                    title: mcp_stored_str(&doc, index.fields.title),
                    doc_type: mcp_stored_str(&doc, index.fields.doc_type),
                    status: mcp_stored_opt_str(&doc, index.fields.status),
                    archived: mcp_stored_str(&doc, index.fields.archived) == "true",
                });
            }
            let truncated = total > hits.len();
            Ok::<_, crate::tools::ToolError>(QueryResult {
                hits,
                limit,
                truncated,
                total,
            })
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("search", &join))??;
        // The stale-path guard is released only after the read finished.
        drop(guard);
        Ok(Json(result))
    }
}

/// Which part of the vault the search tool queries: all (the default) covers docs and issues together, docs covers docs only, issues covers issues only. The three values are stable wire identifiers — renames are breaking changes.
//
// The enum values are LOAD-BEARING internally — the surface-eval
// harness extracts them as the scope-route discriminators (the
// `op_map.toml` rows for `doc_query`/`issue_query`), so a rename would
// break scoped resolution. That machinery is internal and stays out of
// the client-facing schema text.
//
// Stays dual-defined: the CLI scopes via the verb, not a flag.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchScope {
    /// Docs and issues together — the whole vault (default).
    #[default]
    All,
    /// Docs only (anything not indexed as an issue).
    Docs,
    /// Issues only.
    Issues,
}

/// Arguments for `search` (mirrors `nask search` — the whole vault by
/// default; `scope` narrows the corpus).
//
// Stays dual-defined: the `limit`/`query` help texts differ per
// frontend (the CLI documents exit-code UX and result caveats, the
// wire documents the default), the CLI takes `query` as a required
// positional while the wire defaults it to "", and the CLI scopes via
// the verb (`search` / `doc query` / `issue query`) while the wire
// scopes via the `scope` param.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    /// Query DSL string (grammar reference: the nask://reference/query-dsl resource). Empty matches everything in scope.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub query: String,
    /// Corpus to search: all (default; docs + issues), docs (docs only), or issues (issues only).
    #[serde(default)]
    pub scope: SearchScope,
    /// Maximum number of results (default 20; 0 is rejected loudly — a zero-size page is an error, never an unbounded or empty run).
    #[serde(default = "default_query_limit")]
    pub limit: usize,
}

/// Read a stored tantivy field as a String (empty when absent).
fn mcp_stored_str(doc: &tantivy::TantivyDocument, field: tantivy::schema::Field) -> String {
    doc.get_first(field)
        .and_then(|value| tantivy::schema::Value::as_str(&value))
        .map_or_default(str::to_string)
}

/// Read a stored tantivy field as an Option<String>.
fn mcp_stored_opt_str(
    doc: &tantivy::TantivyDocument,
    field: tantivy::schema::Field,
) -> Option<String> {
    doc.get_first(field)
        .and_then(|value| tantivy::schema::Value::as_str(&value))
        .map(str::to_string)
}

/// The default result limit for `search` — the shared paginated-read
/// default (the unified `list` tool's `limit` sources the same
/// constant; single source, no drift).
const fn default_query_limit() -> usize {
    nask_core::unified::DEFAULT_PAGE_LIMIT
}
