// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! nask-mcp — rmcp 3.x (2026-07-28 spec) MCP server exposing Nask vault
//! capabilities over stdio.
//!
//! Parity rule: every MCP tool has a CLI counterpart (an exact pair in
//! [`PARITY`] or a documented fold in [`MCP_ONLY`]), and the CLI carries
//! additional host-side and porcelain leaves ([`CLI_ONLY`]) — enforced by
//! `tests/mcp_test.rs`, walking the real clap tree (`nask::command_tree`) and the
//! macro-generated `tool_router()`.
//!
//! Structure follows the rmcp `counter.rs` pattern: tools and prompts live
//! on separate `#[tool_router]` / `#[prompt_router]` inherent impl blocks;
//! resources are hand-written (no macro exists); `#[tool_handler]`
//! `#[prompt_handler]` are stacked on `impl ServerHandler` with a manual
//! `get_info()`.

//!
//! Module map: `server` holds the transport/lifecycle side (the
//! `ServerHandler` impl, resources, stdio entrypoints) and `tools/*`
//! hold the per-domain `#[tool]` handlers. This root keeps the shared
//! type definitions (crate-visible to the tool modules) plus the router
//! combiners that assemble the tool surface.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Surface metadata tables live in the shared layer; re-exported
// so the parity tests and tool-filter consumers keep their `nask_mcp::`
// paths.
pub use nask_api::{CLI_ONLY, MCP_ONLY, PARITY};
// The shared always-enabled floor: the same predicate the
// CLI enforcement uses, so gating agrees across transports.
use nask_api::gating::ALWAYS_ENABLED;
use nask_core::{
    index, issue,
    tool_filter::{ToolAnnotation, ToolFilter, ToolGatingConfig},
    vault::Vault,
};
use rmcp::{
    RoleServer,
    handler::server::router::{prompt::PromptRouter, tool::ToolRouter},
    service::{Peer, RequestContext},
};
// `resource_listing` is public for the surface-eval resources census:
// the census measures the same assembly the server serves.
pub use server::{resource_listing, run_stdio, run_stdio_async};
use thiserror::Error;
pub use tools::{
    docs::{DocCreateArgs, DocImportArgs, EditArgs, EditOpArg, ReadArgs},
    issues::{IssueCreateArgs, IssueUpdateArgs},
    listing::{ListArgs, ListKind},
    prompts::{NewAdrArgs, TriageArgs},
    query::{SearchArgs, SearchScope},
};

mod content_policy;
#[cfg(feature = "http")]
pub mod http;
mod server;
mod tools;

/// Default port for the native HTTP transport (`--http`), shared by the
/// server binary's argument defaults and the transport module.
pub const HTTP_DEFAULT_PORT: u16 = 8300;

/// Default bind address for the native HTTP transport — loopback only,
/// shared by the server binary's argument defaults and the transport
/// module.
pub const HTTP_DEFAULT_BIND: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

/// Errors from constructing the server.
#[derive(Debug, Error)]
pub enum NaskServerError {
    /// No `.nask/` directory at or above the start path. Loud and
    /// actionable: the message names `NASK_VAULT` as the
    /// desktop-launcher fix (chat clients can rarely run `nask init`
    /// from a terminal) and keeps `nask init` for terminals.
    #[error(
        "no nask vault found at or above {0} — desktop launchers: set NASK_VAULT to the vault \
         path; terminals: run nask init first"
    )]
    NoVault(PathBuf),
    /// `NASK_VAULT` is set but points at no vault. The desktop-fix
    /// advice ("set `NASK_VAULT`") would be wrong here — it IS set — so
    /// the message names the offending value and the two recoveries
    /// (fix the var, or unset it and init).
    #[error(
        "NASK_VAULT is set to {0}, but no nask vault was found at or above it — fix NASK_VAULT \
         to a vault path, or unset it and run nask init first"
    )]
    NoVaultEnv(PathBuf),
    /// I/O failure while discovering the vault.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid tool gating config (unknown tool name, malformed YAML, etc.).
    #[error("tools config error: {0}")]
    ToolFilter(#[from] nask_core::tool_filter::ToolFilterError),
}

/// The Nask MCP server: tools, resources, and prompts over one vault.
#[derive(Clone)]
pub struct NaskServer {
    vault: Vault,
    tool_router: ToolRouter<Self>,
    prompt_router: PromptRouter<Self>,
    /// Per-vault mutation lock. rmcp dispatches tool calls
    /// concurrently and every mutating tool is a read-modify-write
    /// (read file -> transform -> write file), so without serialization
    /// two in-flight calls on the same file clobber each other's
    /// snapshots — a silent lost update. The `Arc` keeps one lock per
    /// server across handler clones; each mutating handler acquires it
    /// around its RMW (reads never take it, so they stay concurrent).
    mutation_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-vault index-rebuild single-flight lock. rmcp
    /// dispatches tool calls concurrently, and a write leaves the next
    /// `search` on the stale-rebuild path — without this lock, N
    /// pipelined searches all enter `index::build` and race tantivy's
    /// directory lock (`LockBusy` / killed-writer / missing meta.json).
    /// With it, the first stale-path searcher rebuilds (inside
    /// `spawn_blocking`) while the rest wait here, then re-probe
    /// staleness and skip straight to the query — holding this guard
    /// until their read completes, so a later rebuild can never replace
    /// the index directory under an open reader. Pure
    /// reads on a fresh index never acquire it (the cheap
    /// `rebuild_pending` probe gates entry), so search stays concurrent
    /// in the common case.
    index_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-target-path mutation locks, keyed by the target doc/issue id.
    /// The per-vault `mutation_lock`
    /// serializes every mutation globally; this map layers per-target
    /// serialization on top of it: mutations touching the SAME
    /// doc/issue are ordered by the target's own lock before they
    /// contend on the per-vault lock, so same-target edit/create calls
    /// apply atomically and in acquisition order even if the per-vault
    /// lock is later relaxed to allow cross-target parallelism. The id
    /// (not the file path) is the key: ids are stable across category
    /// and status moves, so a mutation racing a concurrent move still
    /// serializes with it — two different path strings would silently
    /// key two different locks for one target.
    ///
    /// Lock order is strictly target-then-vault in every mutating
    /// handler: a task holding a target lock may wait on the vault
    /// lock, but no task ever holds the vault lock while waiting on a
    /// target lock (creates/imports take only the vault lock), so no
    /// deadlock is reachable. Entries are never removed: a server
    /// session touches at most the vault's doc/issue ids (bounded), and
    /// removing an entry could hand a NEW mutex to a caller racing an
    /// in-flight holder of the old one, silently breaking
    /// serialization.
    target_locks: Arc<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// The shared linked-commits cache (HEAD-oid-keyed, one per
    /// server/vault). The MCP server is long-lived, so repeated `read`
    /// `view: commits` calls and close-time captures with an unchanged
    /// HEAD reuse the walk — building a fresh cache per call would
    /// make the cache inert. The CLI is single-shot per invocation
    /// and uses a fresh cache by design.
    linked_cache: Arc<nask_core::git_links::LinkedCommitsCache>,
    /// Tool gating filter from `nask.yaml` `tools:` block. Shared across
    /// all clones; hot-reload replaces the inner filter under write lock.
    tool_filter: Arc<std::sync::RwLock<ToolFilter>>,
    /// Path to `nask.yaml` for mtime-based hot-reload checks.
    config_path: PathBuf,
    /// Last known mtime of `nask.yaml`. `None` means "not yet read" or
    /// "file does not exist" (no config = all enabled).
    config_mtime: Arc<std::sync::Mutex<Option<std::time::SystemTime>>>,
    /// The connected client peer, set on first request. Used to send
    /// `notifications/tools/list_changed` after hot-reload. `None` until
    /// the first `list_tools` or `call_tool` captures it.
    peer: Arc<tokio::sync::Mutex<Option<Peer<RoleServer>>>>,
}

// ---------------------------------------------------------------------------
// Shared vault/issue helpers used by several domain modules. Kept
// at the crate root so they keep their original private visibility
// (crate-wide: every module descends from the root).
// ---------------------------------------------------------------------------

/// Convert a `fields` JSON object arg into the core `--field` tuple
/// shape: JSON scalars map to YAML scalars
/// (numbers stay numbers, strings stay strings), so the map matches the
/// CLI's `--field` YAML-scalar semantics. Errors render the ONE wire
/// rejection envelope — the helpers exist only to serve
/// tool handlers, so every `?`-propagation from them is already
/// envelope-shaped.
fn field_args(
    fields: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
) -> Result<Vec<(String, serde_yaml::Value)>, crate::tools::ToolError> {
    let Some(map) = fields else {
        return Ok(Vec::new());
    };
    map.iter()
        .map(|(key, value)| {
            let yaml = serde_yaml::to_value(value).map_err(crate::tools::ToolError::rejection)?;
            Ok((key.clone(), yaml))
        })
        .collect()
}

/// Read one issue by id, resolving across every status subdirectory.
fn read_issue_on_disk(vault: &Vault, id: &str) -> Result<issue::Issue, crate::tools::ToolError> {
    issue::read_issue(vault, id).map_err(|error| {
        crate::tools::ToolError::rejection(match error {
            issue::IssueError::NotFound(_) => format!("issue not found: {id}"),
            other => other.to_string(),
        })
    })
}

/// List all issues under `issues/`, sorted by path.
fn list_issues_on_disk(vault: &Vault) -> Result<Vec<issue::Issue>, crate::tools::ToolError> {
    let mut issues = Vec::new();
    for path in index::markdown_files(vault, &vault.issues_dir())
        .map_err(crate::tools::ToolError::rejection)?
    {
        let text = fs::read_to_string(&path).map_err(crate::tools::ToolError::rejection)?;
        let parsed =
            issue::parse_issue(&nask_core::graph::vault_relative_path(vault, &path), &text)
                .map_err(crate::tools::ToolError::rejection)?;
        issues.push(parsed);
    }
    Ok(issues)
}

/// The agent-readable refresh-error mapping (defense-in-depth at the
/// MCP boundary): the in-process single-flight
/// lock and the cross-process index-build flock make rebuild races
/// unreachable, so a residual lock-class error can only come from an
/// external process doing something outside the lock discipline — it is
/// mapped to a retry-guided, agent-readable message, and every other
/// refresh failure gets the `search must work` actionable prefix. Raw
/// engine chains never ride the wire; they stay on stderr via the
/// callers' logging.
fn map_index_refresh_error(error: impl std::fmt::Display) -> String {
    let text = error.to_string();
    if text.contains("LockBusy") || text.contains("Lockfile") {
        "index refresh in progress (another nask process); retry the search".to_owned()
    } else {
        format!(
            "search must work — index refresh failed: {text} \
             (retry, or run nask vault index rebuild to rebuild the index)"
        )
    }
}

/// The join-error mapping for a bridged blocking task on a
/// protocol-channel surface (resources, prompts): a panic or
/// cancellation inside the blocking pool is an infrastructure failure —
/// the rmcp error channel, never a domain result (the `ToolError` twin
/// is [`crate::tools::blocking_join_error`]). `what`
/// names the bridged operation for the readable message.
pub(crate) fn blocking_join_mcp_error(
    what: &str,
    join: &tokio::task::JoinError,
) -> rmcp::ErrorData {
    rmcp::ErrorData::internal_error(format!("{what} task failed: {join}"), None)
}

// ---------------------------------------------------------------------------
// Server construction & shared private methods
// ---------------------------------------------------------------------------

impl NaskServer {
    /// Discover the vault from the current working directory (honoring the
    /// `NASK_VAULT` env override, like the CLI) and build the server
    /// around it.
    ///
    /// # Errors
    ///
    /// [`NaskServerError::NoVault`] when no `.nask/` directory is found
    /// (and `NASK_VAULT` is unset); [`NaskServerError::NoVaultEnv`] when
    /// `NASK_VAULT` is set but points at no vault (the offending value is
    /// named); [`NaskServerError::Io`] when the working
    /// directory cannot be read.
    pub fn new() -> Result<Self, NaskServerError> {
        let start = std::env::current_dir()?;
        let vault = Vault::discover_with_env(&start).map_err(|error| match error {
            nask_core::vault::VaultError::EnvVaultNotFound(path) => {
                NaskServerError::NoVaultEnv(path)
            }
            _ => NaskServerError::NoVault(start.clone()),
        })?;
        Self::with_vault(vault)
    }

    /// Discover the vault walking up from `start`.
    ///
    /// # Errors
    ///
    /// [`NaskServerError::NoVault`] when no `.nask/` directory is found at
    /// or above `start`.
    pub fn discover_from(start: &Path) -> Result<Self, NaskServerError> {
        let vault = Vault::discover(start).map_err(|_| NaskServerError::NoVault(start.into()))?;
        Self::with_vault(vault)
    }

    /// Build the server around an already-discovered vault.
    ///
    /// # Errors
    ///
    /// [`NaskServerError::ToolFilter`] when the `tools:` config references
    /// an unknown tool name in deny/enable lists.
    pub fn with_vault(vault: Vault) -> Result<Self, NaskServerError> {
        let tool_router = Self::tool_router();
        let annotations = tool_annotations_from_router(&tool_router);
        let config_path = vault.root.join(".nask").join("nask.yaml");

        // Load tools config; config parse errors → warn + all-enabled.
        let gating_config = vault.tool_gating_config().unwrap_or_else(|e| {
            eprintln!("nask: tools config parse warning: {e}; all tools enabled");
            ToolGatingConfig::default()
        });

        // Unknown tool names → hard error (loud at startup).
        let tool_filter = ToolFilter::new(gating_config, &annotations)?;

        // Record initial mtime for hot-reload.
        let initial_mtime = std::fs::metadata(&config_path)
            .ok()
            .and_then(|m| m.modified().ok());

        Ok(Self {
            vault,
            tool_router,
            prompt_router: Self::prompt_router(),
            mutation_lock: Arc::new(tokio::sync::Mutex::new(())),
            index_lock: Arc::new(tokio::sync::Mutex::new(())),
            target_locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            linked_cache: Arc::new(nask_core::git_links::LinkedCommitsCache::new()),
            tool_filter: Arc::new(std::sync::RwLock::new(tool_filter)),
            config_path,
            config_mtime: Arc::new(std::sync::Mutex::new(initial_mtime)),
            peer: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    /// Acquire the per-target serialization lock for a doc/issue id.
    ///
    /// Every single-target mutating handler takes this lock (keyed by
    /// the target id) BEFORE the per-vault `mutation_lock`, so
    /// same-target mutations are ordered by the target's own lock and
    /// then globally by the vault lock. The map entry is
    /// created on first use and never removed — see the `target_locks`
    /// field docs for the reasoning.
    async fn target_lock(&self, target_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.target_locks.lock().await;
            Arc::clone(
                map.entry(target_id.to_string())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    /// Refresh the full-text index before a search, honoring the
    /// `index.auto` toggle: with auto-indexing on (default)
    /// a missing or stale index is rebuilt; with it off, a missing index
    /// is still built on demand (search must work) but a stale one is
    /// used as-is, with a stderr warning (stderr is the MCP log
    /// channel). `nask vault index rebuild` (or `nask vault doctor
    /// fix`) rebuilds explicitly either way.
    ///
    /// # Single-flight rebuild
    ///
    /// Concurrent stale-path callers serialize on [`Self::index_lock`]:
    /// the first rebuilds inside `spawn_blocking` (the fingerprint walk
    /// and tantivy writer are blocking work that must not sit on a
    /// runtime thread); the waiters re-probe staleness via
    /// `index::rebuild_pending` and skip straight to the query. A fresh
    /// index takes only the probe (no lock, one bridged probe).
    ///
    /// # Held guard
    ///
    /// On the stale path this returns the owned `index_lock` guard, and
    /// the caller MUST hold it across its bridged open+query: releasing
    /// it before the read would let the next waiter's rebuild replace
    /// the index directory under an open reader (a missing-segment read
    /// — the window the bridged hop widens). The fresh path returns
    /// `None` — it
    /// takes no lock, so steady-state reads stay concurrent.
    ///
    /// # Bridged probe
    ///
    /// The staleness probe itself is blocking work — `index_auto` reads
    /// the config file and `rebuild_pending` walks one `stat` per vault
    /// file — so it rides `spawn_blocking` too; only the single-flight
    /// lock acquisition stays on the runtime thread. The async task
    /// holds the `index_lock` guard across the blocking rebuild (a tokio
    /// Mutex guard is `Send`; the blocking task never takes the lock, so
    /// no deadlock is reachable).
    ///
    /// # Search-during-write contract
    ///
    /// Writes hold `mutation_lock`, never `index_lock`. Results are
    /// as-of the last completed rebuild (a consistent point-in-time
    /// view); a write landing mid-rebuild leaves the build's
    /// start-of-build snapshot stale, so the NEXT search rebuilds —
    /// catch-up is monotone, no errors, no lost updates (search is
    /// read-only).
    ///
    /// # Errors
    ///
    /// A mapped render of `index::rebuild_per_policy` /
    /// `Vault::index_auto` errors — see [`map_index_refresh_error`].
    async fn refresh_index_for_search(
        &self,
    ) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, crate::tools::ToolError> {
        // The probe (config read + fingerprint stat walk) is blocking
        // work: run it on the blocking pool. The single-flight lock is
        // taken afterwards, on the runtime thread, and held across the
        // bridged rebuild (and, on the stale path, returned to the
        // caller to hold across its read).
        let vault = self.vault.clone();
        let (auto, pending) = tokio::task::spawn_blocking(move || {
            let auto = vault
                .index_auto()
                .map_err(|error| crate::tools::ToolError::rejection(error.to_string()))?;
            let pending = index::rebuild_pending(&vault, auto).map_err(|error| {
                crate::tools::ToolError::rejection(map_index_refresh_error(error))
            })?;
            Ok::<_, crate::tools::ToolError>((auto, pending))
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("index probe", &join))??;
        let guard = if pending {
            // Single-flight: exactly one concurrent searcher rebuilds;
            // the rest wait on the tokio Mutex and re-probe after the
            // winner releases — they skip and go straight to the query,
            // holding the guard until their read completes. The tokio
            // Mutex (not std) is deliberate: the guard is held across
            // the spawn_blocking .await. The rebuild body (fs walk +
            // tantivy writer) is blocking work — it must not sit on a
            // runtime thread, so it runs inside `spawn_blocking`.
            let guard = self.index_lock.clone().lock_owned().await;
            let vault = self.vault.clone();
            let outcome =
                tokio::task::spawn_blocking(move || index::rebuild_per_policy(&vault, auto))
                    .await
                    .map_err(|join| crate::tools::blocking_join_error("index rebuild", &join))?;
            outcome.map_err(|error| {
                crate::tools::ToolError::rejection(map_index_refresh_error(error))
            })?;
            Some(guard)
        } else {
            None
        };
        if !auto {
            // The stale-warning probe (needs_rebuild + Index::open) is
            // blocking work on the auto-indexing-off path.
            let vault = self.vault.clone();
            tokio::task::spawn_blocking(move || {
                if index::needs_rebuild(&vault)
                    && index::Index::open(&vault).is_ok_and(|index| index.is_some())
                {
                    eprintln!(
                        "index: stale (auto-indexing is off; run nask vault index rebuild \
                         to rebuild)"
                    );
                }
            })
            .await
            .map_err(|join| crate::tools::blocking_join_error("index probe", &join))?;
        }
        Ok(guard)
    }

    /// Check whether a tool is enabled for a client.
    /// Always-enabled tools (`vault_info`, `validate`) bypass the
    /// filter.
    ///
    /// `client_id` is `None` when the client identity cannot be determined
    /// (e.g. during `get_tool` which has no request context). When
    /// `None`, the default (non-client-specific) config is used.
    fn is_tool_enabled(&self, tool_name: &str, client_id: Option<&str>) -> bool {
        if ALWAYS_ENABLED.contains(&tool_name) {
            return true;
        }
        self.tool_filter
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_enabled(tool_name, client_id)
    }

    /// Extract a stable client identifier from the request context.
    ///
    /// Uses the client's `Implementation.name` from the initialize
    /// handshake as the identity key. Returns `None` when peer info
    /// is not yet available (pre-initialize or transport without
    /// client metadata).
    ///
    /// This is the key matched against `clients:` in `nask.yaml`.
    fn client_id_from_ctx(context: &RequestContext<RoleServer>) -> Option<String> {
        context
            .peer
            .peer_info()
            .map(|info| info.client_info.name.clone())
    }

    /// Hot-reload the tool filter if `nask.yaml` has changed since the
    /// last check. Returns `true` when the filter changed (caller should
    /// fire `listChanged`).
    fn maybe_reload_filter(&self) -> bool {
        let current_mtime = std::fs::metadata(&self.config_path)
            .ok()
            .and_then(|m| m.modified().ok());

        let mut last_mtime = self
            .config_mtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if current_mtime == *last_mtime {
            return false;
        }

        // Config file changed — reload.
        let config = self.vault.tool_gating_config().unwrap_or_default();
        let mut filter = self
            .tool_filter
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match filter.reload(config) {
            Ok(changed) => {
                *last_mtime = current_mtime;
                changed
            }
            Err(e) => {
                eprintln!("nask: tools config reload error: {e}; keeping previous config");
                *last_mtime = current_mtime;
                false
            }
        }
    }
}

impl NaskServer {
    /// The full MCP tool surface: every domain module's router merged
    /// into one [`ToolRouter`] (the sanctioned rmcp multi-module
    /// pattern). The composition root keeps the same name, signature,
    /// and visibility — `tests/mcp_test.rs` and the golden-snapshot
    /// gate keep walking this exact path.
    ///
    /// The wire surface is merge-order independent: rmcp's
    /// [`ToolRouter::list_all`] sorts alphabetically, which is what the
    /// committed `tools_list_order.json` golden locks in.
    #[must_use]
    pub fn tool_router() -> ToolRouter<Self> {
        let mut router = Self::meta_tools_router()
            + Self::config_tools_router()
            + Self::docs_tools_router()
            + Self::delete_tools_router()
            + Self::elements_tools_router()
            + Self::issues_tools_router()
            + Self::listing_tools_router()
            + Self::query_tools_router()
            + Self::resource_tools_router();
        // rmcp derives each tool's `outputSchema` from its `Json<T>` return
        // type at macro expansion and offers no suppression form; clearing
        // it on the composed records keeps every surface (registry walks,
        // `tools/list`, the goldens) schema-free. Structured results are
        // unaffected: the schema is advertisement, never consulted on the
        // call path, and `Json<T>` still populates `structuredContent`.
        //
        // The per-call `full_payload` escape hatch of the content policy is
        // declared here too: the property rides every composed record, so
        // every tool advertises it uniformly and `tools/list` stays
        // connection-independent by construction (a static record, never a
        // per-connection variation). The boundary consumes the argument.
        for route in router.map.values_mut() {
            route.attr.output_schema = None;
            let schema = std::sync::Arc::make_mut(&mut route.attr.input_schema);
            if let Some(properties) = schema.get_mut("properties").and_then(|p| p.as_object_mut()) {
                properties.insert(
                    content_policy::FULL_PAYLOAD_ARG.to_string(),
                    content_policy::escape_hatch_property(),
                );
            }
        }
        router
    }
}

/// Extract [`ToolAnnotation`]s from a tool router by inspecting each
/// registered tool's annotations, plus `CLI_ONLY` destructive commands that
/// are subject to gating but have no MCP counterpart.
fn tool_annotations_from_router<S: Send + Sync + 'static>(
    router: &ToolRouter<S>,
) -> Vec<ToolAnnotation> {
    let mut annotations: Vec<ToolAnnotation> = router
        .list_all()
        .into_iter()
        .map(|tool| {
            let destructive = tool
                .annotations
                .as_ref()
                .and_then(|a| a.destructive_hint)
                .unwrap_or(false);
            ToolAnnotation {
                name: tool.name.to_string(),
                destructive,
            }
        })
        .collect();

    // CLI_ONLY destructive synthetics come from the shared gating table
    // — the same rows the CLI consumes, so both frontends gate
    // one identical set. The drift gate (`surface_snapshots.rs`) proves
    // the table's router-tool half against this very registry.
    let router_names: std::collections::BTreeSet<String> =
        annotations.iter().map(|a| a.name.clone()).collect();
    for (name, destructive) in nask_api::TOOL_ANNOTATIONS {
        if !router_names.contains(*name) {
            annotations.push(ToolAnnotation {
                name: (*name).to_string(),
                destructive: *destructive,
            });
        }
    }

    annotations
}

// ---------------------------------------------------------------------------
// Tool handlers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests: direct branch coverage for `map_index_refresh_error`
// (defense-in-depth mapping): the lock-class branch is by design
// unreachable in-process, so both renders are pinned as contract here.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod refresh_error_mapping_tests {
    use super::map_index_refresh_error;
    use nask_core::index::IndexError;

    #[test]
    fn lock_class_renders_the_retry_guided_message() {
        // The external-process lock-class residual (unreachable via the
        // in-process lock discipline) maps to the retry
        // message — raw engine noise never rides the wire.
        for text in [
            "Failed to acquire Lockfile: `LockBusy`",
            "renamed a Lockfile .tmp away under us",
        ] {
            assert_eq!(
                map_index_refresh_error(text),
                "index refresh in progress (another nask process); retry the search",
                "{text}"
            );
        }
    }

    #[test]
    fn generic_error_keeps_the_actionable_prefix_and_raw_chain() {
        // Every non-lock refresh failure keeps the `search must work`
        // actionable prefix, names the doctor repair path, and retains
        // the raw error text in the message.
        let io = IndexError::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        let rendered = map_index_refresh_error(&io);
        assert!(
            rendered.starts_with("search must work — index refresh failed: "),
            "{rendered}"
        );
        assert!(rendered.contains("nask vault index rebuild"), "{rendered}");
        assert!(
            rendered.contains(&io.to_string()),
            "raw chain retained in-text: {rendered}"
        );
        assert!(
            rendered.contains("(retry, or run nask vault index rebuild to rebuild the index)"),
            "{rendered}"
        );
    }
}
