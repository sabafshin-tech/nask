// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! In-memory integration tests for the Nask MCP server.
//!
//! Pattern (rmcp Finding 8): `tokio::io::duplex` + a `ClientHandler` impl
//! over the same `serve()` path the stdio server uses — no stdio, no
//! sockets. Teardown is `client.cancel()` then joining the server task.
//!
//! Parity (Finding 10): the CLI subcommand tree (walked via clap
//! introspection in `nask::command_tree()`) is checked against the
//! macro-generated `NaskServer::tool_router()` through the public
//! [`nask_mcp::PARITY`] table — both directions.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::too_many_lines,
    reason = "end-to-end MCP scenarios read as one checklist; splitting scatters fixtures and assertions across helpers"
)]

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;

use nask_core::doc;
use nask_core::parse::Document;
use nask_core::vault::Vault;

/// Read an issue's current version token via the MCP `read` tool —
/// the canonical source for the issue-side caller token.
async fn mcp_issue_version(client: &Client, issue_id: &str) -> String {
    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id,
                "all": true,
            }))),
        )
        .await
        .expect("issue read");
    assert!(
        !read.is_error.unwrap_or(false),
        "issue read for version: {}",
        first_text(&read)
    );
    let json = read.structured_content.expect("structured");
    json["version"].as_str().expect("version field").to_string()
}

/// The issue's version token, or `<unreadable>` when the read fails — a
/// tolerant read for tests whose point is that a bad write can leave the
/// file unparseable.
async fn mcp_issue_version_tolerant(client: &Client, issue_id: &str) -> String {
    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id,
                "all": true,
            }))),
        )
        .await
        .expect("issue read");
    if read.is_error.unwrap_or(false) {
        return "<unreadable>".to_string();
    }
    read.structured_content
        .and_then(|json| json["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| "<unreadable>".to_string())
}

/// Read a doc's current version token via the MCP `read` tool.
async fn mcp_doc_version(client: &Client, doc_id: &str) -> String {
    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
            }))),
        )
        .await
        .expect("doc read");
    assert!(
        !read.is_error.unwrap_or(false),
        "doc read for version: {}",
        first_text(&read)
    );
    let json = read.structured_content.expect("structured");
    json["version"].as_str().expect("version field").to_string()
}
/// Read one frontmatter field of a doc through the `read` tool's meta
/// view (the `doc_frontmatter_get` fold successor):
/// `None` when the field is absent (the retired tool's
/// `present: false` semantics — the inventory simply carries no entry).
async fn mcp_frontmatter_get(
    client: &Client,
    id: &str,
    field: &str,
) -> anyhow::Result<Option<String>> {
    let meta = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "meta"}))),
        )
        .await?;
    assert!(!meta.is_error.unwrap_or(false), "{}", first_text(&meta));
    let json = meta.structured_content.expect("meta view");
    assert_eq!(json["view"], "meta");
    let fields = json["fields"].as_array().expect("fields array");
    Ok(fields
        .iter()
        .find(|entry| entry["key"] == field)
        .map(|entry| entry["value"].as_str().expect("value").to_string()))
}

use nask_mcp::{NaskServer, PARITY};
use rmcp::{
    ClientHandler, ServiceError, ServiceExt,
    model::{
        CallToolRequestParams, ClientConfig, ContentBlock, ErrorCode, GetPromptRequestParams,
        ReadResourceRequestParams, ResourceContents,
    },
    service::ClientServiceExt,
};
use serde_json::json;

type Client = rmcp::service::RunningService<rmcp::RoleClient, TestClient>;

/// Convert a `json!` object literal into the `JsonObject` argument map
/// `CallToolRequestParams::with_arguments` expects.
fn args(value: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().expect("arguments object").clone()
}

#[derive(Debug, Default, Clone)]
struct TestClient;

impl ClientHandler for TestClient {}

/// A test client negotiating the 2026-07-28 protocol version — used by
/// the caching-hint tests (the hints only ride a 2026-07-28+
/// negotiation, mirroring the `list_tools` gate).
struct TestClient2026(ClientConfig);

impl ClientHandler for TestClient2026 {
    fn get_info(&self) -> ClientConfig {
        self.0.clone()
    }
}

/// Create a fresh temp vault (`.nask/` skeleton only; `docs/` appears on
/// first write). The `author:` config is pinned so author-resolving writes
/// never depend on the host's git identity.
fn temp_vault(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-mcp-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    Vault::init(&dir, "TEST").expect("vault init");
    nask_core::test_support::set_vault_author(&dir, "mcp-tester")
        .expect("pin the scratch vault author");
    dir
}

/// Pin the full FSM into a temp vault's config (the built-in default is
/// the simple workflow; these tests walk the review pipeline).
fn enable_fsm(root: &std::path::Path) {
    let path = root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&path).unwrap();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&nask_core::workflow::fsm_status_config_text());
    fs::write(&path, text).unwrap();
}

/// The server/vault-level actor-override seam: like [`temp_vault`], but
/// re-pins a deterministic `author:` into the vault's `.nask/nask.yaml`.
/// The production `author::resolve` chain (`NASK_ACTOR` env → vault
/// `author:` → git identity) is untouched — the fixture supplies the
/// SECOND stage explicitly, so MCP tests never mutate process env
/// (`set_var`/temp-env) to control the actor, every test resolves the
/// same actor regardless of parallel scheduling, and the
/// `NASK_AGENT`/`NASK_ON_BEHALF_OF` env slot stays available in
/// production.
fn temp_vault_with_actor(name: &str, actor: &str) -> std::path::PathBuf {
    let dir = temp_vault(name);
    nask_core::test_support::set_vault_author(&dir, actor).expect("pin the vault author");
    dir
}

/// Spawn the server over an in-memory duplex pair and connect a test client.
async fn spawn_server(vault: Vault) -> (tokio::task::JoinHandle<anyhow::Result<()>>, Client) {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server_handle = tokio::spawn(async move {
        let server = NaskServer::with_vault(vault)?;
        server.serve(server_transport).await?.waiting().await?;
        anyhow::Ok(())
    });
    let client = TestClient
        .serve(client_transport)
        .await
        .expect("client should connect");
    (server_handle, client)
}

/// Spawn the server over an in-memory duplex pair and connect a client
/// wired directly at the 2026-07-28 protocol version.
///
/// rmcp 3.2.0 (PR #1228, "keep initialize on legacy protocol versions")
/// refuses to negotiate ANY non-legacy protocol version over the legacy
/// `initialize` handshake — a client that asks for `V_2026_07_28` via
/// `.serve()` (the default `ClientLifecycleMode::Initialize`) is silently
/// answered with the server's newest legacy version (2025-11-25), which
/// turns OFF the caching hints the 2026-07-28 tests assert. The
/// sanctioned way to reach a 2026-07-28 peer is the discover path
/// (per-request metadata) or a directly-wired pair with the protocol
/// version pinned up front — the `serve_directly` wiring upstream's own
/// cache-hint tests use. Not `async`: every await happens inside the spawned
/// server task, so the pair is built synchronously.
fn spawn_server_2026(
    vault: Vault,
) -> (
    tokio::task::JoinHandle<anyhow::Result<()>>,
    rmcp::service::RunningService<rmcp::RoleClient, TestClient2026>,
) {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let mut client_info = ClientConfig::default();
    client_info.protocol_version = rmcp::model::ProtocolVersion::V_2026_07_28;
    let client_handler = TestClient2026(client_info);
    let server = NaskServer::with_vault(vault).expect("server construction");
    // The server's peer is the client, whose `ClientConfig` pins 2026-07-28 —
    // `RequestContext::protocol_version()` reads it, so the
    // `supports_cache_hints` gate rides for every request.
    let server = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(
        server,
        server_transport,
        Some(client_handler.get_info()),
    );
    let server_handle = tokio::spawn(async move {
        server.waiting().await?;
        anyhow::Ok(())
    });
    // Mirror for the client: the peer is the server, whose `ServerConfig`
    // pins the same agreed version.
    let mut server_peer_info = rmcp::model::ServerConfig::default();
    server_peer_info.protocol_version = rmcp::model::ProtocolVersion::V_2026_07_28;
    let client = rmcp::service::serve_directly::<rmcp::RoleClient, _, _, _, _>(
        client_handler,
        client_transport,
        Some(server_peer_info.into()),
    );
    (server_handle, client)
}

/// Cancel the client and join the server task.
async fn teardown(server_handle: tokio::task::JoinHandle<anyhow::Result<()>>, client: Client) {
    client.cancel().await.expect("client should cancel");
    server_handle
        .await
        .expect("server task should join")
        .expect("server should exit cleanly");
}

/// The first text block of a call result, or "" when absent.
fn first_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(ContentBlock::as_text)
        .map_or_default(|text| text.text.clone())
}

/// Hard ceiling on one tool call inside a test:
/// a regression that strands a pending request — a killed server task,
/// a lost response frame — must fail in 30 s with the test and phase
/// named, never hang the suite forever (the suite-killer class of failure).
async fn bounded_call(
    phase: &'static str,
    client: &Client,
    params: CallToolRequestParams,
) -> anyhow::Result<rmcp::model::CallToolResult> {
    tokio::time::timeout(std::time::Duration::from_secs(30), client.call_tool(params))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "timed out after 30s in {phase}: the pending tool call never resolved \
                 (a stranded request, not a slow one)"
            )
        })?
        .map_err(|error| anyhow::anyhow!("tool call errored in {phase}: {error}"))
}

async fn read_version(client: &Client, id: &str) -> anyhow::Result<String> {
    let result = bounded_call(
        "read_version",
        client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))),
    )
    .await?;
    anyhow::ensure!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    Ok(result.structured_content.expect("read")["version"]
        .as_str()
        .expect("version")
        .to_string())
}

/// Resolve a docs-tree file by name wherever the type placement put it.
///
/// Creation now lands built-in types under their family directory, so a
/// fixture that reads back a tool-created document resolves the real path
/// and falls back to the docs root for a file that is not written yet.
fn doc_path(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    fn walk(dir: &std::path::Path, target: &str, found: &mut Option<std::path::PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'))
                {
                    continue;
                }
                walk(&path, target, found);
            } else if path.file_name().and_then(|name| name.to_str()) == Some(target)
                && found.is_none()
            {
                *found = Some(path);
            }
        }
    }
    let target = format!("{name}.md");
    let mut found = None;
    walk(&root.join("docs"), &target, &mut found);
    found.unwrap_or_else(|| root.join("docs").join(target))
}

/// `ping` is absent (initialize/transport is the protocol health check;
/// no user depends on it). It must be gone from the registry AND
/// unroutable.
#[tokio::test]
async fn ping_tool_is_deleted_and_unroutable() -> anyhow::Result<()> {
    let (server_handle, client) = spawn_server(Vault::init(&temp_vault("ping"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        !names.contains(&"ping"),
        "ping must be gone from the registry: {names:?}"
    );
    // The call fails at the protocol level (unknown tool) or as an
    // isError result, depending on where the router rejects it.
    let result = client.call_tool(CallToolRequestParams::new("ping")).await;
    match result {
        Err(_) => {}
        Ok(result) => {
            assert!(
                result.is_error.unwrap_or(false),
                "calling the deleted ping tool must fail"
            );
        }
    }
    teardown(server_handle, client).await;
    Ok(())
}

/// A client handler that counts `notifications/tools/list_changed`.
#[derive(Debug, Default, Clone)]
struct ListChangedClient(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl ClientHandler for ListChangedClient {
    async fn on_tool_list_changed(
        &self,
        _context: rmcp::service::NotificationContext<rmcp::RoleClient>,
    ) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The server MUST fire `notifications/tools/list_changed` when the
/// tool surface changes. The implementation point is the hot-reload
/// path in `ServerHandler::list_tools`: when `nask.yaml`'s `tools:`
/// block changes between two `tools/list` calls, the peer registered on
/// the first call receives the notification.
#[tokio::test]
async fn tools_list_changed_notification_fires_on_surface_change() -> anyhow::Result<()> {
    let root = temp_vault("list-changed");
    let config_path = root.join(".nask/nask.yaml");
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server_handle = tokio::spawn(async move {
        let server = NaskServer::with_vault(Vault::init(&root, "TEST")?)?;
        server.serve(server_transport).await?.waiting().await?;
        anyhow::Ok(())
    });
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client = ListChangedClient(counter.clone())
        .serve(client_transport)
        .await
        .expect("client should connect");

    // First list registers the peer and reads the (absent) config.
    let _ = client.list_all_tools().await?;

    // Change the gating surface behind the server's back: deny a tool.
    fs::write(config_path, "tools:\n  deny:\n    - doc_create\n")?;

    // The second list triggers the hot-reload (mtime changed) and the
    // notification fires. Poll for the delivery with a bounded timeout.
    let _ = client.list_all_tools().await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut observed = 0;
    while tokio::time::Instant::now() < deadline {
        observed = counter.load(std::sync::atomic::Ordering::SeqCst);
        if observed >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        observed >= 1,
        "tools/list_changed must fire when the tool set changes"
    );

    client.cancel().await.expect("client should cancel");
    server_handle
        .await
        .expect("server task should join")
        .expect("server should exit cleanly");
    Ok(())
}

#[tokio::test]
async fn initialize_advertises_nask_identity() -> anyhow::Result<()> {
    let (server_handle, client) = spawn_server(Vault::init(&temp_vault("identity"), "TEST")?).await;

    // The initialize handshake must advertise nask's own
    // identity — not the rmcp SDK's build-env name/version ("rmcp" /
    // "3.1.2") that `Implementation::from_build_env()` would bake in.
    let info = client
        .peer_info()
        .expect("initialize handshake must have completed");
    let server_info = info
        .server_info
        .as_ref()
        .expect("server must advertise its implementation");
    assert_eq!(server_info.name, "nask");
    assert_eq!(server_info.version, env!("CARGO_PKG_VERSION"));

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn vault_info_reports_root_and_counts() -> anyhow::Result<()> {
    let root = temp_vault("vault-info");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(!result.is_error.unwrap_or(false));
    let info = result
        .structured_content
        .as_ref()
        .expect("vault_info returns structured content");
    assert_eq!(info["doc_count"], 0);
    assert_eq!(info["issue_count"], 0);
    assert!(
        info["root"]
            .as_str()
            .unwrap_or_default()
            .contains("nask-mcp-vault-info")
    );

    // Two docs and one issue appear in the counts.
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "a"),
        "---\ntype: doc\ntitle: A\n---\n\n# A\n",
    )?;
    fs::write(
        doc_path(&vault.root, "b"),
        "---\ntype: doc\ntitle: B\n---\n\n# B\n",
    )?;
    fs::create_dir_all(vault.issues_dir())?;
    fs::write(
        vault.issues_dir().join("c.md"),
        "---\ntype: issue\ntitle: C\nstatus: open\n---\n\n## Description\n\n",
    )?;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    let info = result.structured_content.expect("structured content");
    assert_eq!(info["doc_count"], 2);
    assert_eq!(info["issue_count"], 1);
    // The auto-indexing toggle defaults to on.
    assert_eq!(info["index_auto"], true, "default index_auto: {info}");

    teardown(server_handle, client).await;
    Ok(())
}

/// `vault_info`, `read view: overview`, `validate` and its scoped form
/// agree on one docs-tree doc plus one registered doc: a stale register
/// entry adds no managed count and is reported by the whole-vault run.
#[tokio::test]
async fn vault_info_overview_and_validate_agree_on_registered_doc_counts() -> anyhow::Result<()> {
    let root = temp_vault("registered-counts-parity");
    let vault = Vault::init(&root, "TEST")?;
    doc::create_doc(
        &vault,
        "doc",
        "Counted",
        Some(
            "# Counted\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n\
             ## Related\n\n- Related docs: [[README]]\n",
        ),
    )?;
    fs::write(
        root.join("README.md"),
        "# Readme\n\nSee [[missing-target]].\n",
    )?;
    let config_path = root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path)?;
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n  GONE.md: raw\n");
    fs::write(&config_path, config)?;
    let (server_handle, client) = spawn_server(vault).await;

    let info = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(!info.is_error.unwrap_or(false), "{}", first_text(&info));
    let info = info.structured_content.expect("vault info");
    assert_eq!(info["doc_count"], 2, "docs-tree plus registered: {info}");
    assert_eq!(
        info["managed_doc_count"], 1,
        "the stale entry adds no managed count: {info}"
    );
    assert_eq!(info["issue_count"], 0, "{info}");

    let overview = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "anything-unresolvable", "view": "overview"
            }))),
        )
        .await?;
    assert!(
        !overview.is_error.unwrap_or(false),
        "{}",
        first_text(&overview)
    );
    let overview = overview.structured_content.expect("overview view");
    assert_eq!(overview["docs"]["total"], 2, "{overview}");
    assert_eq!(
        overview["docs"]["by_source"]["frontmatter"], 1,
        "{overview}"
    );
    assert_eq!(overview["docs"]["by_source"]["register"], 1, "{overview}");
    assert_eq!(overview["docs"]["unimported"], 0, "{overview}");
    assert!(
        overview["docs"]["by_type"]
            .as_array()
            .is_some_and(
                |rows| rows.contains(&json!(["doc", 1])) && rows.contains(&json!(["raw", 1]))
            ),
        "{overview}"
    );

    let whole = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!whole.is_error.unwrap_or(false), "{}", first_text(&whole));
    let whole = whole.structured_content.expect("whole validate");
    assert_eq!(whole["validated"], 2, "{whole}");
    assert!(
        whole["findings"].as_array().is_some_and(|reports| reports
            .iter()
            .any(|report| report["path"] == "README.md")
            && reports.iter().any(|report| report["path"] == "GONE.md")),
        "whole-vault validate reports the registered file and the stale entry: {whole}"
    );

    let scoped = client
        .call_tool(
            CallToolRequestParams::new("validate").with_arguments(args(&json!({
                "paths": ["README.md"]
            }))),
        )
        .await?;
    assert!(!scoped.is_error.unwrap_or(false), "{}", first_text(&scoped));
    let scoped = scoped.structured_content.expect("scoped validate");
    assert_eq!(scoped["validated"], 1, "{scoped}");
    let reports = scoped["findings"].as_array().expect("findings");
    assert_eq!(reports.len(), 1, "{scoped}");
    assert_eq!(reports[0]["path"], "README.md", "{scoped}");
    assert!(
        reports[0]["findings"].as_array().is_some_and(|findings| {
            findings.iter().any(|finding| finding["rule"] == "WIKILINK")
                && findings
                    .iter()
                    .all(|finding| finding["rule"] != "SCHEMA" && finding["rule"] != "SECTIONS")
        }),
        "{scoped}"
    );
    assert!(
        scoped.get("findings_count").is_none(),
        "scoped calls omit the sample companions: {scoped}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The structured-result half of the outputSchema policy: the served
/// `tools/list` carries no schema, yet a representative call still
/// returns its structured payload — `Json<T>` results keep populating
/// `structuredContent` without a declared output schema.
#[tokio::test]
async fn tool_list_omits_output_schema_and_calls_keep_structured_content() -> anyhow::Result<()> {
    let root = temp_vault("structured-content-without-output-schema");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let listed = client.list_all_tools().await?;
    let with_schema: Vec<&str> = listed
        .iter()
        .filter(|tool| tool.output_schema.is_some())
        .map(|tool| tool.name.as_ref())
        .collect();
    assert!(
        with_schema.is_empty(),
        "the served tools/list still declares outputSchema: {with_schema:?}",
    );

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(!result.is_error.unwrap_or(false));
    let structured = result
        .structured_content
        .expect("structuredContent must survive without a declared output schema");
    assert!(
        structured.is_object(),
        "the vault_info structured payload stays an object: {structured}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The cooked read's content gate — a `markdown` result
/// over the 2,048 B gate ships the summary in `content` plus the payload
/// in `structuredContent`; `full_payload: true` restores the serialized
/// JSON. The payload's version is the SHA-256 of its content.
#[tokio::test]
async fn markdown_view_content_gate_and_full_payload_escape() -> anyhow::Result<()> {
    let root = temp_vault("markdown-gate");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A doc whose serialized markdown payload exceeds the gate.
    let body = "gate line\n".repeat(350);
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Gate Doc",
                "body": body,
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );

    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "gate-doc",
                "view": "markdown",
            }))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    // Over the gate: `content` is the compact summary, not the JSON copy.
    let text = first_text(&read);
    let summary: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(summary["summary"], true, "gated summary: {text}");
    assert_eq!(summary["location"], "structuredContent");
    assert!(summary["hint"].as_str().unwrap().contains("full_payload"));

    // The structured payload carries the cooked shape, and the version
    // is the SHA-256 of the served content.
    let payload = read.structured_content.expect("structured payload");
    assert_eq!(payload["view"], "markdown");
    let content = payload["content"].as_str().expect("content");
    assert!(
        content.contains("gate line"),
        "the body serves in structuredContent"
    );
    assert_eq!(
        payload["version"].as_str().expect("version"),
        nask_core::edit_batch::version_for(content),
        "sha256(content) == version"
    );

    // The escape hatch restores the serialized JSON in `content`.
    let restored = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "gate-doc",
                "view": "markdown",
                "full_payload": true,
            }))),
        )
        .await?;
    assert!(
        !restored.is_error.unwrap_or(false),
        "{}",
        first_text(&restored)
    );
    let restored_text = first_text(&restored);
    assert!(
        restored_text.starts_with('{') && restored_text.contains("\"markdown\""),
        "full_payload restores the serialized JSON"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `comments {op: show}` returns one comment (with its reply subtree),
/// rejects an unknown id loudly naming the target, the id, and the
/// thread count, and a selection over the content gate ships the
/// summary in `content` plus the payload in `structuredContent`.
#[tokio::test]
async fn comments_show_selects_one_comment_and_gates_correctly() -> anyhow::Result<()> {
    let root = temp_vault_with_actor("comment-show", "mcp-commenter");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Host",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let mut version = read_version(&client, &id).await?;
    let big = "x".repeat(2_400);
    let added = call_comments(
        &client,
        json!({"target": &id, "op": "add", "body": big, "expect_version": version}),
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    version = added.structured_content.expect("added")["version"]
        .as_str()
        .expect("version")
        .to_string();
    let replied = call_comments(
        &client,
        json!({
            "target": &id,
            "op": "add",
            "body": "reply body",
            "reply_to": "c1",
            "expect_version": version,
        }),
    )
    .await?;
    assert!(
        !replied.is_error.unwrap_or(false),
        "{}",
        first_text(&replied)
    );

    // Selecting c1 returns just c1 with its reply subtree.
    let selected = client
        .call_tool(
            CallToolRequestParams::new("comments").with_arguments(args(&json!({
                "target": id,
                "op": "show",
                "comment_id": "c1",
            }))),
        )
        .await?;
    assert!(
        !selected.is_error.unwrap_or(false),
        "{}",
        first_text(&selected)
    );
    let payload = selected.structured_content.clone().expect("structured");
    let comments = payload["comments"].as_array().expect("comments");
    // The index carries the selection and its reply entry, identity and
    // attribution only (the body rides `comment`).
    assert_eq!(comments.len(), 2, "selected index: {payload}");
    assert_eq!(comments[0]["id"], "c1");
    assert_eq!(comments[0].get("reply_to"), None, "{payload}");
    assert_eq!(comments[1]["id"], "c1-r1");
    assert_eq!(comments[1]["reply_to"], "c1", "{payload}");
    // The single-comment arm mirrors the selection verbatim.
    assert_eq!(payload["comment"]["id"], "c1", "{payload}");
    assert_eq!(payload["op"], "show", "{payload}");

    // Over the gate: the summary rides `content`, the payload stays in
    // structuredContent; `full_payload: true` restores.
    let text = first_text(&selected);
    let summary: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(summary["summary"], true, "gated selection: {text}");
    let restored = client
        .call_tool(
            CallToolRequestParams::new("comments").with_arguments(args(&json!({
                "target": id,
                "op": "show",
                "comment_id": "c1",
                "full_payload": true,
            }))),
        )
        .await?;
    assert!(
        first_text(&restored).starts_with('{'),
        "full_payload restores the serialized JSON"
    );

    // The reply selects by its own id (empty replies).
    let reply = client
        .call_tool(
            CallToolRequestParams::new("comments").with_arguments(args(&json!({
                "target": id,
                "op": "show",
                "comment_id": "c1-r1",
            }))),
        )
        .await?;
    let payload = reply.structured_content.expect("structured");
    assert_eq!(payload["comments"][0]["id"], "c1-r1");
    assert!(payload["comments"][0].get("replies").is_none());

    // An unknown id is a loud typed rejection naming target/id/count.
    let missing = client
        .call_tool(
            CallToolRequestParams::new("comments").with_arguments(args(&json!({
                "target": id,
                "op": "show",
                "comment_id": "c9",
            }))),
        )
        .await?;
    assert!(missing.is_error.unwrap_or(false), "unknown id must reject");
    let message = first_text(&missing);
    assert!(
        message.contains("c9") && message.contains(&id) && message.contains("2 comment(s)"),
        "{message}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn vault_info_exposes_index_auto_toggle() -> anyhow::Result<()> {
    let root = temp_vault("vault-info-toggle");
    let vault = Vault::init(&root, "TEST")?;
    // Turn auto-indexing off in the vault config.
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nindex:\n  auto: false\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(!result.is_error.unwrap_or(false));
    let info = result.structured_content.expect("structured content");
    assert_eq!(
        info["index_auto"], false,
        "index.auto: false must be exposed: {info}"
    );

    // A stale index is still searchable (search must work): create a doc,
    // build the index once, then add another doc — the stale index misses
    // it without failing.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(
                &json!({"doc_type": "doc", "title": "Stale Index Doc"}),
            )),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let query = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "stale", "limit": 10, "scope": "docs"}),
        )))
        .await?;
    assert!(!query.is_error.unwrap_or(false), "{}", first_text(&query));

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_create_read_list_query_roundtrip() -> anyhow::Result<()> {
    let (server_handle, client) = spawn_server(Vault::init(&temp_vault("docs"), "TEST")?).await;

    // Create an ADR doc from the built-in template.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "adr", "title": "Adopt ZFS"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created
        .structured_content
        .as_ref()
        .expect("structured content");
    let id = created_json["id"].as_str().expect("doc id").to_string();
    assert!(
        id.starts_with("TEST-"),
        "id should use the vault prefix: {id}"
    );
    assert_eq!(created_json["doc_type"], "adr");
    assert_eq!(created_json["title"], "Adopt ZFS");
    assert!(
        created_json["path"]
            .as_str()
            .unwrap_or_default()
            .ends_with("adr/ADR-0001-adopt-zfs.md"),
        "ADRs land at docs/adr/ADR-NNNN-<slug>.md: {created_json:?}"
    );

    // Read it back by id: the meta view carries the metadata and the
    // frontmatter inventory (the doc_read fold successor); the full
    // view carries the body.
    let read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "meta"}))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("structured content");
    assert_eq!(read_json["view"], "meta");
    assert_eq!(read_json["title"], "Adopt ZFS");
    assert_eq!(read_json["doc_type"], "adr");
    // The bundled adr template defaults the status.
    assert_eq!(read_json["status"], "proposed");
    let full = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "full"}))),
        )
        .await?;
    assert!(!full.is_error.unwrap_or(false), "{}", first_text(&full));
    let full_json = full.structured_content.expect("structured content");
    let body: String = full_json["lines"]
        .as_array()
        .expect("numbered lines")
        .iter()
        .map(|line| {
            line["text"].as_str().unwrap_or_default().to_string()
                // The LF terminator is omitted; absent means `"\n"`.
                + line["terminator"].as_str().unwrap_or("\n")
        })
        .collect();
    assert!(
        body.contains("### Context"),
        "the full view's numbered lines reassemble the body: {body}"
    );

    // List, filtered by type (the unified `list` tool).
    let list = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "doc_type": "adr"}))),
        )
        .await?;
    let list_json = list.structured_content.expect("structured content");
    let docs = list_json["docs"].as_array().expect("docs array");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0]["id"], id);

    // Query (rebuilds the index on demand) — docs scope.
    let query = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "ZFS", "limit": 10, "scope": "docs"}))),
        )
        .await?;
    assert!(!query.is_error.unwrap_or(false), "{}", first_text(&query));
    let query_json = query.structured_content.expect("structured content");
    let hits = query_json["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["title"], "Adopt ZFS");

    // A query with no matches is not an error.
    let empty = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "nonexistent-xyzzy", "limit": 10, "scope": "docs"}),
        )))
        .await?;
    assert!(!empty.is_error.unwrap_or(false));
    assert_eq!(
        empty.structured_content.expect("hits")["hits"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `read` tool is the MCP face of `nask doc read` — the
/// numbered read surface for the versioned edit loop. It returns 1-based
/// lines in full-document coordinates (byte-exact text, terminator
/// marker, section path, protected flag) plus the SHA-256 version token;
/// `range` slices past the 2,048-line cap; `all` reveals the hidden
/// managed History tail, flagged protected.
#[tokio::test]
async fn read_tool_returns_numbered_surface_for_edit_loop() -> anyhow::Result<()> {
    let root = temp_vault("read-numbered");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "numbered"),
        "---\nid: TEST-000100\ntype: doc\ntitle: Numbered\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Numbered\n\n## Editable\n\nbody\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n\n## History\n\n- old\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "TEST-000100"}))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let read = result
        .structured_content
        .as_ref()
        .expect("structured content");
    assert_eq!(read["id"], "TEST-000100");
    assert_eq!(read["doc_type"], "doc");
    assert_eq!(read["title"], "Numbered");
    assert!(
        read.get("mode").is_none(),
        "the constant mode is omitted: {read}"
    );
    assert!(
        read.get("metrics").is_none(),
        "read metrics are omitted: {read}"
    );
    assert!(
        read["version"].as_str().unwrap().starts_with("sha256:"),
        "SHA-256 version token: {read}"
    );
    assert_eq!(read["total_lines"], 34);

    // Default read hides the managed History tail and the managed
    // frontmatter fields (identity/auto/schema); custom fields and the
    // bounding fences stay visible. Numbers stay full-document.
    let lines = read["lines"].as_array().expect("lines");
    assert_eq!(
        lines.len(),
        22,
        "34 lines minus the hidden managed surface (id/type/title/created/updated, \
         the Related section, and the History tail): {}",
        read["hidden"]
    );
    assert!(
        !lines.iter().any(|line| line["text"] == "## History"),
        "History hidden by default: {read}"
    );
    assert!(
        !lines.iter().any(|line| line["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("id: TEST-000100"))),
        "managed frontmatter fields hidden by default: {read}"
    );
    // The payload names its own recovery — the `hidden_hint`
    // pointer names the `all: true` reveal and the structured reads
    // whenever content is hidden.
    let hint = read["hidden_hint"]
        .as_str()
        .expect("the hidden surface carries its reveal pointer");
    assert!(
        hint.contains("all: true"),
        "the pointer names the all flag: {hint}"
    );
    assert!(
        hint.contains("the elements tool"),
        "the pointer names the structured path: {hint}"
    );
    let owner = lines
        .iter()
        .find(|line| line["text"] == "owner: alice")
        .expect("custom field visible");
    assert!(
        owner.get("protected").is_none(),
        "unprotected lines omit the flag: {owner}"
    );
    assert_eq!(lines[0]["number"], 1);
    assert_eq!(lines[0]["text"], "---");
    assert!(
        lines[0].get("terminator").is_none(),
        "the LF terminator is omitted: {}",
        lines[0]
    );
    assert_eq!(lines[0]["protected"], true, "frontmatter fence protected");
    let body_index = lines
        .iter()
        .position(|line| line["text"] == "body")
        .expect("body line");
    let body = &lines[body_index];
    assert_eq!(body["number"], 14);
    // `section` carries forward — the value is the nearest preceding
    // emitted `section` (absent means unchanged; explicit `null` means
    // no section).
    let mut carried = serde_json::Value::Null;
    for line in &lines[..=body_index] {
        if let Some(value) = line.get("section") {
            carried = value.clone();
        }
    }
    assert_eq!(carried, "Numbered > Editable");
    assert!(
        body.get("protected").is_none(),
        "unprotected lines omit the flag: {body}"
    );

    // `all: true` reveals the hidden tail and the managed frontmatter
    // fields, each flagged protected.
    let all = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "TEST-000100", "all": true}))),
        )
        .await?;
    let all_read = all.structured_content.as_ref().expect("structured content");
    assert!(
        all_read.get("hidden_hint").is_none(),
        "nothing hidden, no reveal pointer: {all_read}"
    );
    let history = all_read["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "## History")
        .expect("history revealed by all: true");
    assert_eq!(history["number"], 32);
    assert_eq!(history["protected"], true);
    let id_line = all_read["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| {
            line["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("id: TEST-000100"))
        })
        .expect("managed field revealed by all: true");
    assert_eq!(id_line["number"], 2);
    assert_eq!(id_line["protected"], true);

    // Edit-loop integration: a mutation bumps the version token,
    // so the next read re-emits (the head is never served stale).
    let all_version = all_read["version"].as_str().expect("version").to_string();
    let edit = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": "TEST-000100",
                "expect_version": all_version,
                "operations": [
                    {"kind": "update", "range": [14, 14], "text": "body edited"}
                ],
            }))),
        )
        .await?;
    assert!(!edit.is_error.unwrap_or(false), "{}", first_text(&edit));

    // `range` slices in full-document coordinates.
    let sliced = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "TEST-000100", "range": [10, 13]}))),
        )
        .await?;
    assert!(!sliced.is_error.unwrap_or(false), "{}", first_text(&sliced));
    let sliced_read = sliced
        .structured_content
        .as_ref()
        .expect("structured content");
    let numbers: Vec<i64> = sliced_read["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, vec![10, 11, 12, 13]);
    assert_eq!(sliced_read["range"][0], 10);
    assert_eq!(sliced_read["range"][1], 13);

    // Out-of-bounds ranges are loud errors naming the line count.
    let oob = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "TEST-000100", "range": [1, 999]}))),
        )
        .await?;
    assert!(oob.is_error.unwrap_or(false), "out-of-bounds must fail");
    assert!(
        first_text(&oob).contains("out of bounds"),
        "the out-of-bounds error is loud: {}",
        first_text(&oob)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The unified `read` tool resolves any target — doc, issue,
/// archived issue, or plain Markdown — and returns the `UnifiedRead`
/// shape (numbered-read fields flattened with the `target` kind).
#[tokio::test]
async fn read_tool_accepts_issue_plain_and_archived_targets() -> anyhow::Result<()> {
    let root = temp_vault("read-unified-targets");
    enable_fsm(&root);
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // A doc, read by id via the unified surface.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Unified",
                "body": "# Unified\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody\n\n## Related\n\nrel\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let doc_read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({"target": doc_id}))),
        )
        .await?;
    assert!(
        !doc_read.is_error.unwrap_or(false),
        "{}",
        first_text(&doc_read)
    );
    let doc_json = doc_read.structured_content.expect("doc read");
    assert_eq!(doc_json["target"], "doc");
    assert_eq!(doc_json["id"], doc_id);
    assert!(
        doc_json.get("mode").is_none(),
        "the constant mode is omitted: {doc_json}"
    );
    assert!(
        doc_json.get("metrics").is_none(),
        "read metrics are omitted: {doc_json}"
    );

    // A plain Markdown file under docs/, read by path.
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(doc_path(&vault.root, "plain-unified"), "# Plain\n\nbody\n")?;
    let plain_read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "docs/plain-unified.md"}))),
        )
        .await?;
    assert!(
        !plain_read.is_error.unwrap_or(false),
        "{}",
        first_text(&plain_read)
    );
    let plain_json = plain_read.structured_content.expect("plain read");
    assert_eq!(plain_json["target"], "plain");
    assert_eq!(plain_json["id"], serde_json::Value::Null);
    assert_eq!(plain_json["total_lines"], 3);

    // An issue, read by id.
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Read me"}))),
        )
        .await?;
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let issue_read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": issue_id, "all": true}))),
        )
        .await?;
    assert!(
        !issue_read.is_error.unwrap_or(false),
        "{}",
        first_text(&issue_read)
    );
    let issue_json = issue_read.structured_content.expect("issue read");
    assert_eq!(issue_json["target"], "issue");
    assert_eq!(issue_json["id"], issue_id);

    // An archived issue, read by id through the archive (closing writes
    // the closed.jsonl record and removes the markdown file; close is a
    // gated exit — walk the FSM to integrate first, per the status
    // machine rules).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &issue_id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": issue_id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }
    let version = mcp_issue_version(&client, &issue_id).await;
    let archived = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": issue_id,
                            "close": "archived for test"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !archived.is_error.unwrap_or(false),
        "{}",
        first_text(&archived)
    );
    let archived_read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": issue_id, "all": true}))),
        )
        .await?;
    assert!(
        !archived_read.is_error.unwrap_or(false),
        "{}",
        first_text(&archived_read)
    );
    let archived_json = archived_read.structured_content.expect("archived read");
    assert_eq!(archived_json["target"], "archived");
    assert_eq!(archived_json["id"], issue_id);

    // The archived record serves the extended views through the same
    // canonical resolution: `section` over its rendered form, `links`
    // over its graph node (the archived pseudo-path), with the orphan
    // status really computed (the record links nothing).
    let archived_section = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id, "view": "section", "section": ["History"]
            }))),
        )
        .await?;
    assert!(
        !archived_section.is_error.unwrap_or(false),
        "section serves an archived record: {}",
        first_text(&archived_section)
    );
    let archived_section_json = archived_section
        .structured_content
        .expect("archived section");
    assert_eq!(archived_section_json["view"], "section");
    assert_eq!(archived_section_json["id"], issue_id);
    let archived_links = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": issue_id, "view": "links"}))),
        )
        .await?;
    assert!(
        !archived_links.is_error.unwrap_or(false),
        "links serves an archived record: {}",
        first_text(&archived_links)
    );
    let archived_links_json = archived_links.structured_content.expect("archived links");
    assert_eq!(archived_links_json["view"], "links");
    assert_eq!(archived_links_json["id"], issue_id);
    assert_eq!(
        archived_links_json["orphans"], true,
        "{archived_links_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `edit` tool applies a versioned batch to any target via
/// the protected-range machinery, with dry-run support.
#[tokio::test]
async fn edit_tool_applies_versioned_batch_with_dry_run() -> anyhow::Result<()> {
    let root = temp_vault("edit-tool");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Editable",
                "body": "# Editable\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nold body\n\n## Related\n\nrel\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let read = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))))
        .await?;
    let read_json = read.structured_content.expect("read").clone();
    let version = read_json["version"].as_str().expect("version").to_string();
    let old_body_line = read_json["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "old body")
        .expect("old body line")
        .clone();
    let line_no = usize::try_from(old_body_line["number"].as_u64().expect("line number"))
        .expect("line number fits usize");

    // Dry-run: validates but writes nothing.
    let dry = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "range": [line_no, line_no], "text": "new body"}
                ],
                "dry_run": true
            }))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry_json = dry.structured_content.expect("dry run");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["changed"], true);
    let file = fs::read_to_string(doc_path(&root, "editable"))?;
    assert!(file.contains("old body"), "dry run must not write: {file}");

    // Real application persists with the canonical write path.
    let applied = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "range": [line_no, line_no], "text": "new body"}
                ],
                "dry_run": false
            }))),
        )
        .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "{}",
        first_text(&applied)
    );
    let applied_json = applied.structured_content.expect("applied");
    assert!(
        applied_json.get("dry_run").is_none(),
        "false dry_run omitted: {applied_json}"
    );
    assert_eq!(applied_json["changed"], true);
    assert_eq!(applied_json["target"], "doc");
    assert!(
        applied_json.get("operation_count").is_none(),
        "{applied_json}"
    );
    assert!(applied_json.get("kinds").is_none(), "{applied_json}");
    assert!(applied_json.get("text").is_none(), "{applied_json}");
    assert_eq!(applied_json["text_omitted"], true);
    // Per-operation pass verdicts ride the success result.
    assert_eq!(
        applied_json["ops"],
        json!([{ "op": 0, "kind": "Update", "ok": true }])
    );
    assert!(applied_json.get("reparse_ok").is_none(), "{applied_json}");
    assert!(
        applied_json.get("new_lint_findings").is_none(),
        "{applied_json}"
    );
    assert!(applied_json.get("links_broken").is_none(), "{applied_json}");
    assert!(
        applied_json["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:")),
        "the report carries the new version: {applied_json:?}"
    );
    let file = fs::read_to_string(doc_path(&root, "editable"))?;
    assert!(file.contains("new body"), "{file}");

    // A stale version is a loud error.
    let stale = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": "sha256:0000",
                "operations": [
                    {"kind": "update", "range": [line_no, line_no], "text": "x"}
                ],
                "dry_run": false
            }))),
        )
        .await?;
    assert!(stale.is_error.unwrap_or(false), "stale version must fail");
    assert!(
        first_text(&stale).contains("stale"),
        "{}",
        first_text(&stale)
    );

    // An edit into a protected managed range is a loud error naming the
    // protection.
    let read2 = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "all": true}))),
        )
        .await?;
    let reread_json = read2.structured_content.expect("read2").clone();
    let v2 = reread_json["version"]
        .as_str()
        .expect("version")
        .to_string();
    let history_line = reread_json["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "## History")
        .expect("history heading line")
        .clone();
    let history_no =
        usize::try_from(history_line["number"].as_u64().expect("line number")).expect("fits");
    let protected = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": v2,
                "operations": [
                    {"kind": "update", "range": [history_no, history_no], "text": "HACKED"}
                ],
                "dry_run": false
            }))),
        )
        .await?;
    assert!(protected.is_error.unwrap_or(false), "protected must fail");
    assert!(
        first_text(&protected).contains("protected"),
        "{}",
        first_text(&protected)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A section-scoped splice payload that would merge the following
/// heading into its last line (the range's trailing separator is not
/// re-supplied) is refused as a structural error naming the separator
/// contract and the fix; the separator-carrying payload stays valid.
#[tokio::test]
async fn edit_tool_refuses_the_splice_that_demotes_the_next_heading() -> anyhow::Result<()> {
    let root = temp_vault("edit-splice-demotion");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let id = create_issue(
        &client,
        "Splice demotion",
        "## Context\n\nCONTEXT-MARKER\n\n## Evidence\n\nEVIDENCE-MARKER",
    )
    .await?;
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("live issue path");
    let before = fs::read(&issue_path)?;
    let version = mcp_issue_version(&client, &id).await;

    let refused = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "section": ["Context"],
                     "text": "## Context\n\nCONTEXT-VIA-MCP-NONL"}
                ],
            }))),
        )
        .await?;
    let error = first_text(&refused);
    assert!(
        refused.is_error.unwrap_or(false),
        "the demoting splice must be refused: {error}"
    );
    assert!(
        error.contains("merges the following heading") && error.contains("separator"),
        "the refusal names the merge and the separator contract: {error}"
    );
    assert_eq!(
        fs::read(&issue_path)?,
        before,
        "nothing written by the refusal"
    );

    // The separator-carrying payload stays valid and keeps `## Evidence`
    // a heading.
    let version = mcp_issue_version(&client, &id).await;
    let applied = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "section": ["Context"],
                     "text": "## Context\n\nCONTEXT-VIA-MCP\n\n"}
                ],
            }))),
        )
        .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "the separator-carrying payload stays valid: {}",
        first_text(&applied)
    );
    let text = fs::read_to_string(&issue_path)?;
    assert!(text.contains("## Evidence"), "{text}");
    assert!(text.contains("CONTEXT-VIA-MCP"), "{text}");

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

/// A mixed-validity batch is rejected with one structured
/// verdict per operation ({op, kind, ok, reason?, suggestion?}) while
/// nothing is written; the error message is the JSON rejection shape so
/// the agent can parse exactly which op failed and why.
#[tokio::test]
async fn edit_tool_rejects_mixed_batch_with_structured_per_op_verdicts() -> anyhow::Result<()> {
    let root = temp_vault("edit-verdicts");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Verdicts",
                "body": "# Verdicts\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ntarget line\n\n## Related\n\nrel\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let read = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))))
        .await?;
    let read_json = read.structured_content.expect("read").clone();
    let version = read_json["version"].as_str().expect("version").to_string();
    let line_no = read_json["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "target line")
        .expect("target line")["number"]
        .as_u64()
        .map(usize::try_from)
        .unwrap()
        .unwrap();

    // 2-op batch where op 1 misses every line.
    let mixed = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "range": [line_no, line_no], "text": "updated line"},
                    {"kind": "delete", "range": [9999, 9999]}
                ]
            }))),
        )
        .await?;
    assert!(mixed.is_error.unwrap_or(false), "mixed batch must fail");
    let verdicts: serde_json::Value =
        serde_json::from_str(first_text(&mixed).trim()).expect("error text is the rejection JSON");
    assert_eq!(verdicts["applied"], json!(false));
    let ops = verdicts["ops"].as_array().expect("ops verdicts");
    assert_eq!(ops.len(), 2, "one verdict per operation");
    assert_eq!(ops[0]["op"], 0);
    assert_eq!(ops[0]["ok"], json!(true));
    assert_eq!(ops[0]["kind"], json!("Update"));
    assert_eq!(ops[1]["op"], 1);
    assert_eq!(ops[1]["ok"], json!(false));
    assert!(
        ops[1]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("9999")),
        "failure names the bad range: {}",
        ops[1]["reason"]
    );
    assert!(
        ops[1]
            .get("suggestion")
            .is_some_and(|s| s.as_str().is_some_and(|s| !s.is_empty())),
        "recovery suggestion present: {}",
        ops[1]
    );

    // Diagnostic only: the target bytes are untouched.
    let file = fs::read_to_string(doc_path(&root, "verdicts"))?;
    assert!(file.contains("target line"), "no partial write: {file}");
    assert!(!file.contains("updated line"), "no partial write: {file}");

    teardown(server_handle, client).await;
    Ok(())
}

/// Update deltas are minimized to their changed inner region over the
/// MCP surface, so two updates whose SELECTED ranges overlap apply
/// cleanly when the minimized deltas land on disjoint bytes; an
/// update whose payload equals its selected text is a no-op write that
/// reports `changed: false`, no history entry, and a stable version.
#[tokio::test]
async fn edit_tool_minimizes_update_deltas_and_reports_no_op_writes() -> anyhow::Result<()> {
    let root = temp_vault("edit-delta-min");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Delta Doc",
                "body": "# Delta Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nalpha line\nbeta line\ngamma line\n\n## Related\n\nrel\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let read = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))))
        .await?;
    let read_json = read.structured_content.expect("read").clone();
    let version = read_json["version"].as_str().expect("version").to_string();
    let line_number = |text: &str| -> anyhow::Result<usize> {
        read_json["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|line| line["text"] == text)
            .map(|line| {
                usize::try_from(line["number"].as_u64().expect("line number")).expect("fits")
            })
            .ok_or_else(|| anyhow::anyhow!("line {text:?} missing from read"))
    };
    let alpha = line_number("alpha line")?;
    let beta = line_number("beta line")?;
    let gamma = line_number("gamma line")?;

    // Overlapping selections ([alpha..=beta] and [beta..=gamma]) whose
    // minimized inner deltas touch disjoint words — the batch applies.
    let minimized = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "range": [alpha, beta], "text": "alpha line\nBETA line"},
                    {"kind": "update", "range": [beta, gamma], "text": "beta line\nGAMMA line"}
                ],
                "dry_run": false
            }))),
        )
        .await?;
    assert!(
        !minimized.is_error.unwrap_or(false),
        "disjoint inner deltas must apply: {}",
        first_text(&minimized)
    );
    let applied_json = minimized.structured_content.expect("applied");
    assert_eq!(applied_json["changed"], true);
    assert!(
        applied_json.get("operation_count").is_none(),
        "{applied_json}"
    );
    assert!(applied_json.get("kinds").is_none(), "{applied_json}");
    assert_eq!(
        applied_json["ops"].as_array().map(Vec::len),
        Some(2),
        "{applied_json}"
    );
    let file = fs::read_to_string(doc_path(&root, "delta-doc"))?;
    assert!(file.contains("alpha line"), "{file}");
    assert!(file.contains("BETA line"), "{file}");
    assert!(file.contains("GAMMA line"), "{file}");

    // The empty delta: replacing a line with its own text writes nothing
    // and returns the unchanged version with no history entry.
    let read2 = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))))
        .await?;
    let reread_json = read2.structured_content.expect("read2").clone();
    let v2 = reread_json["version"]
        .as_str()
        .expect("version")
        .to_string();
    let gamma_now = reread_json["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "GAMMA line")
        .expect("gamma line")["number"]
        .as_u64()
        .map(usize::try_from)
        .unwrap()
        .unwrap();
    let noop = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": v2,
                "operations": [
                    {"kind": "update", "range": [gamma_now, gamma_now], "text": "GAMMA line"}
                ],
                "dry_run": false
            }))),
        )
        .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    let noop_json = noop.structured_content.expect("noop");
    assert_eq!(noop_json["changed"], false, "unchanged input is a no-op");
    assert_eq!(noop_json["version"], json!(v2), "no-op keeps the version");
    assert!(
        noop_json.get("history_entry").is_none(),
        "a no-op write omits history_entry: {noop_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The tools config can gate the unified surface (`edit`, `read`) by
/// name — the deny list removes them from `tools/list` and `call_tool`
/// rejects them. Retired line-trio names are not gateable — a `tools:`
/// block naming one is FATAL at startup, with `nask doctor --fix` as
/// the sanctioned repair path (normalization covered by the
/// `tool_filter` unit tests).
#[tokio::test]
async fn tools_config_gates_unified_surface_and_rejects_retired_names() -> anyhow::Result<()> {
    let root = temp_vault("tools-config-gating");
    let vault = Vault::init(&root, "TEST")?;
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(
        &nask_yaml,
        format!("{existing}tools:\n  preset: safe\n  deny: [edit]\n"),
    )?;

    let (server_handle, client) = spawn_server(vault).await;

    // The safe preset keeps `read` (non-destructive) but denies
    // `edit` explicitly — the line ops ride `edit`, so gating the tool
    // gates the whole folded surface.
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(names.contains(&"read"), "read stays under safe: {names:?}");
    assert!(!names.contains(&"edit"), "edit gated by safe: {names:?}");

    teardown(server_handle, client).await;

    // A retired name in `tools:` is FATAL at startup (the loud-error
    // posture; no silent no-op).
    let root2 = temp_vault("tools-config-retired-name");
    let vault2 = Vault::init(&root2, "TEST")?;
    let nask_yaml2 = root2.join(".nask/nask.yaml");
    let existing2 = fs::read_to_string(&nask_yaml2)?;
    fs::write(
        &nask_yaml2,
        format!("{existing2}tools:\n  deny: [doc_line_insert]\n"),
    )?;
    let Err(error) = NaskServer::with_vault(vault2) else {
        panic!("a retired gating name must be fatal at startup")
    };
    let message = error.to_string();
    assert!(
        message.contains("doc_line_insert"),
        "the fatal error names the retired tool: {message}"
    );

    Ok(())
}

/// A tool gated off by `tools:` config must reject with the gating key
/// and a recovery pointer — mirroring the CLI wording — while keeping
/// the -32602 wire error class; a bare "unknown tool" would make
/// gating indistinguishable from a typo.
#[tokio::test]
async fn gated_tool_rejection_names_the_gating_config() -> anyhow::Result<()> {
    let root = temp_vault("gated-rejection-hint");
    let vault = Vault::init(&root, "TEST")?;
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(&nask_yaml, format!("{existing}tools:\n  deny: [search]\n"))?;

    let (server_handle, client) = spawn_server(vault).await;
    let denied = client
        .call_tool(
            CallToolRequestParams::new("search").with_arguments(args(&json!({"query": "x"}))),
        )
        .await
        .expect_err("a gated tool must reject");
    let ServiceError::McpError(data) = denied else {
        panic!("expected McpError, got: {denied:?}");
    };
    assert_eq!(
        data.code,
        ErrorCode::INVALID_PARAMS,
        "the wire error class stays -32602"
    );
    let message = data.message.to_string();
    assert!(
        message.contains("disabled by the vault's tools config"),
        "the rejection names the gate: {message}"
    );
    assert!(
        message.contains("search"),
        "the rejection names the tool: {message}"
    );
    assert!(
        message.contains(".nask/nask.yaml"),
        "the rejection carries the recovery pointer: {message}"
    );
    let payload = data.data.expect("gating data payload");
    assert_eq!(payload["tool"], "search");
    assert_eq!(payload["gated"], true);
    assert_eq!(payload["config"], "tools");

    teardown(server_handle, client).await;
    Ok(())
}

/// The line ops of the unified `edit` tool route through the same
/// protected-range machinery, so a line addressed inside the managed
/// History tail is rejected loudly and the file stays untouched.
#[tokio::test]
async fn edit_line_ops_preserve_managed_content_protection() -> anyhow::Result<()> {
    let root = temp_vault("line-wrapper");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Lined",
                "body": "# Lined\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nfirst\n\n## Related\n\nrel\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // Resolve the managed History heading line number from a full read.
    let read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "all": true}))),
        )
        .await?;
    let read_content = read.structured_content.expect("read");
    let version = read_content["version"]
        .as_str()
        .expect("version")
        .to_string();
    let history_line = read_content["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "## History")
        .expect("history heading")
        .clone();
    let history_number =
        usize::try_from(history_line["number"].as_u64().expect("line number")).expect("fits");

    // The line op must reject a replace into the managed History heading.
    let hijack = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "line": history_number, "content": "## HACKED"}]),
        false,
    )
    .await?;
    assert!(hijack.is_error.unwrap_or(false), "protected line must fail");
    let hijack_shape: serde_json::Value =
        serde_json::from_str(&first_text(&hijack)).expect("structured rejection JSON");
    assert!(
        first_text(&hijack).contains("protected"),
        "expected protected error, got: {}",
        first_text(&hijack)
    );
    let file = fs::read_to_string(doc_path(&root, "lined"))?;
    assert!(file.contains("## History"), "History intact: {file}");
    assert!(!file.contains("## HACKED"), "no hijack: {file}");

    // A normal editable line still works through the element op.
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "anchor": "first", "content": "second"}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    assert!(
        ok.structured_content
            .as_ref()
            .and_then(|value| value["version"].as_str())
            .is_some(),
        "line edit must return a new version"
    );
    assert!(
        hijack_shape["applied"].as_bool() == Some(false),
        "rejection carries the applied:false shape"
    );
    let file = fs::read_to_string(doc_path(&root, "lined"))?;
    assert!(file.contains("second"), "{file}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn list_kind_doc_reports_unimported_and_malformed_without_failing() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("list-resilient"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // One conformant doc, one plain-markdown unimported doc, one
    // malformed doc (a bad file must not fail the whole listing with a
    // bare parse error).
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Good Doc"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    fs::write(
        doc_path(&vault.root, "legacy"),
        "# Legacy heading\n\nOld body.\n",
    )?;
    fs::write(
        doc_path(&vault.root, "malformed"),
        "---\ntitle: [unclosed\n---\nbody\n",
    )?;

    let list = client
        .call_tool(CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "doc"}))))
        .await?;
    assert!(
        !list.is_error.unwrap_or(false),
        "list(kind: doc) must not fail on a malformed doc: {}",
        first_text(&list)
    );
    let list_json = list.structured_content.expect("structured content");
    let docs = list_json["docs"].as_array().expect("docs array");
    assert_eq!(docs.len(), 1, "good doc listed: {list_json}");
    assert_eq!(docs[0]["title"], "Good Doc");
    let unimported = list_json["unimported"]
        .as_array()
        .expect("unimported array");
    assert_eq!(unimported.len(), 1, "unimported listed: {list_json}");
    assert!(
        unimported[0]["id"]
            .as_str()
            .unwrap_or_default()
            .starts_with("idx-"),
        "ephemeral id: {unimported:?}"
    );
    assert!(
        unimported[0]["path"]
            .as_str()
            .unwrap_or_default()
            .ends_with("legacy.md"),
        "unimported path: {unimported:?}"
    );
    let errors = list_json["errors"].as_array().expect("errors array");
    assert_eq!(errors.len(), 1, "per-file error: {list_json}");
    assert!(
        errors[0]["path"]
            .as_str()
            .unwrap_or_default()
            .ends_with("malformed.md"),
        "error names the bad file: {errors:?}"
    );
    assert!(
        !errors[0]["message"].as_str().unwrap_or_default().is_empty(),
        "error carries the reason: {errors:?}"
    );

    // A doc_type filter hides unimported docs (they have no valid type),
    // while per-file errors still ride along.
    let filtered = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "doc_type": "doc"}))),
        )
        .await?;
    let filtered_json = filtered.structured_content.expect("structured content");
    assert_eq!(filtered_json["docs"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        filtered_json["unimported"].as_array().map(Vec::len),
        None,
        "filter hides unimported (the empty annex is omitted): {filtered_json}"
    );
    assert_eq!(
        filtered_json["errors"].as_array().map(Vec::len),
        Some(1),
        "errors still reported: {filtered_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `list --kind doc` serves a registered file: it is a doc row with its
/// own path and the entry's declared type, never an `unimported` entry,
/// the type filter serves it, and `read`'s `meta` view reports the same
/// identity for the same name.
#[tokio::test]
async fn list_kind_doc_serves_a_registered_file_with_its_declared_type() -> anyhow::Result<()> {
    let root = temp_vault("registered-listing");
    let vault = Vault::init(&root, "TEST")?;
    fs::write(vault.root.join("README.md"), "# Readme\n\nAuthored body.\n")?;
    // A second entry carrying a stale block: the register owns the file's
    // identity and metadata, so the block's id, type and status reach no
    // listing row.
    fs::write(
        vault.root.join("GUIDE.md"),
        "---\nid: TEST-stale01\ntype: adr\ntitle: Stale Title\nstatus: published\n\
         created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
         # Guide\n\nAuthored body.\n",
    )?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n  GUIDE.md: raw\n"),
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // A docs-tree doc so the listing mixes the two sources.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Docs Doc"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );

    let list = client
        .call_tool(CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "doc"}))))
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let list_json = list.structured_content.expect("structured content");
    let docs = list_json["docs"].as_array().expect("docs array");
    assert_eq!(docs.len(), 3, "both sources listed: {list_json}");
    let entry = docs
        .iter()
        .find(|doc| {
            doc["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("README.md"))
        })
        .unwrap_or_else(|| panic!("the register entry carries its path: {list_json}"));
    assert_eq!(
        entry["doc_type"], "raw",
        "the row reports the entry's declared type: {list_json}"
    );
    assert_eq!(
        entry["id"], "",
        "the register entry carries no id: {list_json}"
    );
    let stale = docs
        .iter()
        .find(|doc| {
            doc["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("GUIDE.md"))
        })
        .unwrap_or_else(|| panic!("the second entry is listed: {list_json}"));
    assert_eq!(
        stale["id"], "",
        "the stale block's id never reaches the row: {list_json}"
    );
    assert_eq!(
        stale["doc_type"], "raw",
        "the entry's declared type decides, not the block's: {list_json}"
    );
    assert!(
        stale["status"].is_null(),
        "the block's status reaches no listing row: {list_json}"
    );
    assert!(
        list_json["unimported"].as_array().is_none_or(Vec::is_empty),
        "a registered file is never unimported: {list_json}"
    );

    // The type filter reads the reported type.
    let filtered = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "doc_type": "raw"}))),
        )
        .await?;
    assert!(
        !filtered.is_error.unwrap_or(false),
        "{}",
        first_text(&filtered)
    );
    let filtered_json = filtered.structured_content.expect("structured content");
    let rows = filtered_json["docs"].as_array().expect("docs array");
    assert_eq!(rows.len(), 2, "the entries alone: {filtered_json}");
    assert!(
        rows.iter().any(|row| row["path"] == entry["path"]),
        "the filter serves the entry: {filtered_json}"
    );

    // The same name gives the same answer on `read`.
    let read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "README", "view": "meta"}))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let meta = read.structured_content.expect("structured content");
    assert_eq!(meta["source"], "register", "{meta}");
    assert_eq!(meta["path"], entry["path"], "{meta}");
    assert_eq!(meta["doc_type"], "raw", "{meta}");
    assert!(
        meta["status"].is_null(),
        "the meta view reports no status: {meta}"
    );

    // The same name on the stale-block entry: the meta view and the
    // listing row agree on an absent status.
    let stale_meta = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "GUIDE", "view": "meta"}))),
        )
        .await?;
    assert!(
        !stale_meta.is_error.unwrap_or(false),
        "{}",
        first_text(&stale_meta)
    );
    let stale_meta_json = stale_meta.structured_content.expect("structured content");
    assert_eq!(stale_meta_json["source"], "register", "{stale_meta_json}");
    assert!(
        stale_meta_json["status"].is_null(),
        "the meta view reports no status: {stale_meta_json}"
    );
    assert_eq!(
        stale["status"], stale_meta_json["status"],
        "the row and the meta view report the same status: {stale_meta_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn list_kind_doc_and_read_display_h1_title_for_title_less_docs() -> anyhow::Result<()> {
    // The doc listing and meta read (the MCP doc_show mirror) must use
    // the display title (frontmatter → first H1 → stem) — a title-less
    // doc never renders an empty title. A titled doc is unchanged: the
    // frontmatter title still wins over a different H1.
    let root = temp_vault("mcp-titleless");
    let vault = Vault::init(&root, "TEST")?;
    // Manifest: title optional — a hand-written title-less doc
    // classifies as a nask doc.
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: optional\n",
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "titleless"),
        "---\nid: TEST-ab1200\ntype: doc\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n# Title from body H1 only\n\nSome body.\n",
    )?;
    fs::write(
        doc_path(&vault.root, "titled"),
        "---\nid: TEST-ab1300\ntype: doc\ntitle: Frontmatter Title\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n# H1 That Must Lose\n\nBody.\n",
    )?;

    let list = client
        .call_tool(CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "doc"}))))
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let list_json = list.structured_content.expect("structured content");
    let docs = list_json["docs"].as_array().expect("docs array");
    assert_eq!(docs.len(), 2, "{list_json}");
    let titleless = docs
        .iter()
        .find(|doc| doc["id"] == "TEST-ab1200")
        .expect("title-less doc listed");
    assert_eq!(
        titleless["title"], "Title from body H1 only",
        "list(kind: doc) must display the H1-derived title: {list_json}"
    );
    let titled = docs
        .iter()
        .find(|doc| doc["id"] == "TEST-ab1300")
        .expect("titled doc listed");
    assert_eq!(
        titled["title"], "Frontmatter Title",
        "frontmatter title still wins: {list_json}"
    );

    // read (view = meta — the doc_read fold successor) uses the same
    // display title.
    let read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "TEST-ab1200", "view": "meta"}))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("structured content");
    assert_eq!(
        read_json["title"], "Title from body H1 only",
        "read(view=meta) must display the H1-derived title: {read_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_import_refuses_a_declared_type_on_a_docs_tree_input() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("fix-import-type-route"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    fs::create_dir_all(vault.docs_dir().join("guides"))?;
    let path = vault.docs_dir().join("guides/guide.md");
    fs::write(&path, "# Guide\n\nBody.\n")?;

    let import = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["docs/guides/guide.md"],
                "doc_type": "adr",
            }))),
        )
        .await?;
    let files = import.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    let error = files[0]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("in the docs tree") && error.contains("frontmatter"),
        "the refusal names the route and where the type comes from: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path)?,
        "# Guide\n\nBody.\n",
        "the file is byte-identical: no frontmatter was written"
    );

    // A stale register key reports the miss, not a stale success — under
    // every spelling, and with the input named once.
    fs::write(vault.root.join("STALE.md"), "# Stale\n")?;
    let imported = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["STALE.md"]}))),
        )
        .await?;
    let files = imported.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "registered", "{files:?}");
    fs::remove_file(vault.root.join("STALE.md"))?;
    let absolute = vault.root.join("STALE.md").display().to_string();
    for spelling in ["STALE.md", "./STALE.md", absolute.as_str()] {
        let stale = client
            .call_tool(
                CallToolRequestParams::new("doc_import")
                    .with_arguments(args(&json!({"paths": [spelling]}))),
            )
            .await?;
        let files = stale.structured_content.expect("structured content")["files"]
            .as_array()
            .expect("files array")
            .clone();
        assert_eq!(
            files[0]["path"], spelling,
            "the wire names the input it was called with: {files:?}"
        );
        let error = files[0]["error"].as_str().unwrap_or_default();
        assert!(error.contains("no file at"), "{spelling}: {files:?}");
        assert!(
            !error.contains(&format!("doc not found: {spelling}")),
            "{spelling} names the input once: {files:?}"
        );
    }

    // An unterminated frontmatter opener never becomes an entry.
    fs::write(
        vault.root.join("UNTERM.md"),
        "---\ntitle: Unterminated\n\n# Body\n",
    )?;
    let unreadable = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["UNTERM.md"]}))),
        )
        .await?;
    let files = unreadable.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    let error = files[0]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("---"),
        "the unreadable candidate is refused: {files:?}"
    );
    let register = fs::read_to_string(vault.root.join(".nask/nask.yaml"))?;
    assert!(
        !register.contains("UNTERM.md"),
        "nothing was registered: {register}"
    );

    // D9's third id leg over the wire: a file whose stem is another
    // document's frontmatter id reports that class and the citation.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Identity doc"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let identity = created.structured_content.expect("structured content");
    let id = identity["id"]
        .as_str()
        .expect("the created doc's id")
        .to_string();
    fs::write(vault.root.join(format!("{id}.md")), "# Id-named file\n")?;
    let by_id = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": [format!("{id}.md")]}))),
        )
        .await?;
    let files = by_id.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "registered", "{files:?}");
    assert_eq!(
        files[0]["collision"]["resolves_citation"], id,
        "the bare name resolves the document's id: {files:?}"
    );
    assert!(
        files[0]["collision"]["candidates"]
            .as_array()
            .is_some_and(|candidates| candidates
                .iter()
                .any(|candidate| { candidate["class"] == "doc_frontmatter_id" })),
        "the doc-id class rides the wire: {files:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_import_registers_an_out_of_root_file_and_reports_the_route() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("import-register-tool"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let before = "# Readme\n\nBody prose.\n";
    fs::write(vault.root.join("README.md"), before)?;
    fs::create_dir_all(vault.docs_dir().join("guides"))?;
    fs::write(
        vault.docs_dir().join("guides/README.md"),
        "# Nested readme\n",
    )?;

    // The explicit `./` spelling names the repository root file; the
    // colliding docs-tree document is a candidate, not a refusal.
    let import = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["./README.md"]}))),
        )
        .await?;
    assert!(!import.is_error.unwrap_or(false), "{}", first_text(&import));
    let files = import.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "registered", "{files:?}");
    assert_eq!(files[0]["route"], "register", "{files:?}");
    assert_eq!(files[0]["doc_type"], "raw", "{files:?}");
    let collision = &files[0]["collision"];
    assert_eq!(collision["stem"], "README", "{collision}");
    assert!(
        collision["resolves_citation"].is_null(),
        "no issue id owns the bare spelling: {collision}"
    );
    let candidates = collision["candidates"].as_array().expect("candidates");
    assert!(
        candidates.iter().any(|candidate| {
            candidate["class"] == "docs_tree" && candidate["escape"] == "docs/guides/README.md"
        }),
        "the docs-tree class and its escape: {candidates:?}"
    );
    assert!(
        candidates.iter().any(|candidate| {
            candidate["class"] == "register_key" && candidate["escape"] == "./README.md"
        }),
        "the register class and its escape: {candidates:?}"
    );
    assert_eq!(fs::read_to_string(vault.root.join("README.md"))?, before);

    // The three listing surfaces serve it.
    let read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "./README.md"}))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    assert!(
        first_text(&read).contains("Body prose."),
        "read serves the imported entry: {}",
        first_text(&read)
    );
    let listed = client
        .call_tool(CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "doc"}))))
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let listed_json = listed.structured_content.expect("structured content");
    let rows = listed_json["docs"].as_array().expect("docs array");
    assert!(
        rows.iter().any(|row| {
            row["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("README.md"))
        }),
        "the listing serves the entry: {listed_json}"
    );
    let search = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "Body", "scope": "docs"}))),
        )
        .await?;
    assert!(!search.is_error.unwrap_or(false), "{}", first_text(&search));

    // A re-import is the idempotent no-op; a different type updates the
    // entry and leaves the file untouched; an unknown type is refused.
    let again = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["README.md"]}))),
        )
        .await?;
    let files = again.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "already_managed", "{files:?}");

    let updated = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["README.md"],
                "doc_type": "readme",
            }))),
        )
        .await?;
    assert!(
        !updated.is_error.unwrap_or(false),
        "{}",
        first_text(&updated)
    );
    let files = updated.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "updated", "{files:?}");
    assert_eq!(files[0]["route"], "register", "{files:?}");
    assert_eq!(files[0]["doc_type"], "readme", "{files:?}");
    assert_eq!(fs::read_to_string(vault.root.join("README.md"))?, before);

    let again = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["README.md"],
                "doc_type": "readme",
            }))),
        )
        .await?;
    let files = again.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "already_managed", "{files:?}");

    let refused = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["README.md"],
                "doc_type": "no-such-type",
            }))),
        )
        .await?;
    let files = refused.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    let error = files[0]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("unknown doc type: no-such-type") && error.contains("valid types:"),
        "the refusal names the unknown type and the valid set: {error}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A docs tree that cannot be walked degrades the collision report and
/// nothing else: the entry is registered, and the degradation rides the
/// per-file result as `collision_error`.
#[tokio::test]
async fn doc_import_reports_a_degraded_collision_report_over_the_wire() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("wire-degraded-report"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    // A docs tree that is a regular file cannot be walked (ENOTDIR).
    fs::create_dir_all(vault.docs_dir())?;
    fs::remove_dir_all(vault.docs_dir())?;
    fs::write(vault.docs_dir(), "not a directory\n")?;
    fs::write(vault.root.join("README.md"), "# Readme\n")?;

    let import = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["README.md"]}))),
        )
        .await?;
    assert!(!import.is_error.unwrap_or(false), "{}", first_text(&import));
    let files = import.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "registered", "{files:?}");
    assert_eq!(files[0]["route"], "register", "{files:?}");
    assert!(
        files[0]["collision"].is_null(),
        "the report degrades, not the entry: {files:?}"
    );
    let collision_error = files[0]["collision_error"]
        .as_str()
        .expect("the degradation is stated");
    assert!(
        collision_error.contains("Not a directory"),
        "the reason rides the wire: {files:?}"
    );
    let register = fs::read_to_string(vault.root.join(".nask/nask.yaml"))?;
    assert!(
        register.contains("managed_paths:") && register.contains("README.md: raw"),
        "the entry is in the register: {register}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The wire registers a key the writer emits with an escape, and the entry
/// the tool creates is removable — the inverse exists for what the transport
/// wrote.
#[tokio::test]
async fn doc_import_registers_an_escaped_key_the_removal_can_address() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("wire-escaped-key"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let annotations = vec![nask_core::tool_filter::ToolAnnotation {
        name: "read".to_string(),
        destructive: false,
    }];

    for (label, key) in [("newline", "NEW\nLINE.md"), ("bom", "BOM\u{feff}B.md")] {
        for later_entry in [false, true] {
            // Fresh vault state per position: one printable entry, then the
            // escaped one, or the escaped one alone.
            for entry in [
                "FIRST.md",
                "SECOND.md",
                key,
                "NEW\nLINE.md",
                "BOM\u{feff}B.md",
            ] {
                let _ = std::fs::remove_file(vault.root.join(entry));
                let _ = nask_core::config_edit::remove_managed_path(&vault, entry, &annotations);
            }
            if later_entry {
                fs::write(vault.root.join("FIRST.md"), "# First\n")?;
                let imported = client
                    .call_tool(
                        CallToolRequestParams::new("doc_import")
                            .with_arguments(args(&json!({"paths": ["FIRST.md"]}))),
                    )
                    .await?;
                let files = imported.structured_content.expect("structured content")["files"]
                    .as_array()
                    .expect("files array")
                    .clone();
                assert_eq!(files[0]["outcome"], "registered", "{files:?}");
            }
            fs::write(vault.root.join(key), "# Payload\n")?;
            let imported = client
                .call_tool(
                    CallToolRequestParams::new("doc_import")
                        .with_arguments(args(&json!({"paths": [key]}))),
                )
                .await?;
            assert!(
                !imported.is_error.unwrap_or(false),
                "{}",
                first_text(&imported)
            );
            let files = imported.structured_content.expect("structured content")["files"]
                .as_array()
                .expect("files array")
                .clone();
            assert_eq!(
                files[0]["outcome"], "registered",
                "{label}/later={later_entry}: {files:?}"
            );
            let config = fs::read_to_string(vault.root.join(".nask/nask.yaml"))?;
            assert!(
                nask_core::config::managed_paths_register(&config)
                    .get(key)
                    .is_some(),
                "{label}/later={later_entry}: the entry is declared: {config}"
            );

            // The inverse, through the core seam the CLI face calls.
            nask_core::doc::unmanage_doc(&vault, key, &annotations)
                .unwrap_or_else(|error| panic!("{label}/later={later_entry}: {error}"));
            let config = fs::read_to_string(vault.root.join(".nask/nask.yaml"))?;
            assert!(
                nask_core::config::managed_paths_register(&config)
                    .get(key)
                    .is_none(),
                "{label}/later={later_entry}: the entry is gone: {config}"
            );
            if later_entry {
                assert_eq!(
                    nask_core::config::managed_paths_register(&config)
                        .keys()
                        .collect::<Vec<&str>>(),
                    vec!["FIRST.md"],
                    "{label}/later={later_entry}: the sibling survives"
                );
            }
        }
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_import_reports_the_move_and_reads_warnings_at_the_final_path() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("import-move-report"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    fs::create_dir_all(vault.docs_dir())?;
    // A relative link the move cannot re-anchor — the target sits outside
    // the graph's node space — so from `docs/` it resolves and from the
    // family directory it does not. The cheap warning set is graph-free,
    // so the finding is not itself a link rule; the discriminating signal
    // is the read location and the reported path: the vacated path holds
    // nothing, so reading there yields an empty set.
    fs::write(
        doc_path(&vault.root, "foreign-note"),
        "# Foreign Note\n\n[A root file](../CONTRIBUTING.md)\n\nPlain body.\n",
    )?;

    let import = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["foreign-note.md"]}))),
        )
        .await?;
    assert!(!import.is_error.unwrap_or(false), "{}", first_text(&import));
    let files = import.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "converted", "{files:?}");
    let final_path = vault.docs_dir().join("knowledge/foreign-note.md");
    assert_eq!(
        files[0]["path"].as_str(),
        Some("docs/knowledge/foreign-note.md"),
        "the payload reports the final path: {files:?}"
    );
    assert_eq!(
        files[0]["relocated_from"].as_str(),
        Some("docs/foreign-note.md"),
        "the payload reports where the file came from: {files:?}"
    );
    assert!(
        final_path.is_file(),
        "the converted doc landed under its base"
    );
    let warnings = files[0]["warnings"]
        .as_array()
        .expect("a converted doc without its required sections warns");
    assert!(
        !warnings.is_empty(),
        "the warning pass ran at the final path, not at the vacated one: {files:?}"
    );
    for warning in warnings {
        assert_eq!(
            warning["path"].as_str(),
            Some(
                vault
                    .docs_dir()
                    .join("knowledge/foreign-note.md")
                    .strip_prefix(&vault.root)
                    .unwrap()
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/")
                    .as_str()
            ),
            "every warning names the final path: {warning:?}"
        );
    }

    // The same report from the other transport seam: a conformant doc
    // outside its base reports the base it belongs under and the move it
    // took.
    fs::write(
        doc_path(&vault.root, "standing-brief"),
        "---\nid: \"TEST-brf02\"\ntype: \"decision-brief\"\ntitle: \"Standing Brief\"\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Standing Brief\n\nBody.\n",
    )?;
    let placed = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["standing-brief.md"]}))),
        )
        .await?;
    let files = placed.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "already_doc", "{files:?}");
    assert_eq!(
        files[0]["path"].as_str(),
        Some("docs/knowledge/standing-brief.md"),
        "an already-conformant doc is placed too: {files:?}"
    );
    assert_eq!(
        files[0]["expected_base"].as_str(),
        Some("docs/knowledge"),
        "the report names the base the type belongs under: {files:?}"
    );
    assert!(
        files[0]["relocated_from"].is_string(),
        "the report names where the doc came from: {files:?}"
    );

    drop(client.cancel().await);
    let _ = server_handle.await;
    fs::remove_dir_all(&vault.root).ok();
    Ok(())
}

#[tokio::test]
async fn doc_import_converts_with_optional_section_backfill() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("import-tool"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // A plain markdown doc and a typed doc missing its required sections.
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(doc_path(&vault.root, "legacy"), "# Legacy\n\nPlain body.\n")?;
    fs::write(
        doc_path(&vault.root, "typed"),
        "---\ntype: doc\ntitle: Typed\n---\n\n# Typed\n\nContent.\n",
    )?;

    // Default: converts, preserves the body byte-for-byte, no backfill.
    // The typed file has `type:` set but is missing auto fields, so the
    // import takes the overwrite path and requires a caller version.
    // Read the file first to obtain the version token;
    // legacy.md has no `type`, so it goes through fresh conversion and
    // needs no version.
    let typed_version = mcp_doc_version(&client, "typed.md").await;
    let import = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["legacy.md", "typed.md"],
                "expect_version": typed_version,
            }))),
        )
        .await?;
    assert!(!import.is_error.unwrap_or(false), "{}", first_text(&import));
    let files = import.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["outcome"], "converted");
    assert_eq!(files[0]["doc_type"], "doc");
    assert!(
        files[0]["added"]
            .as_array()
            .is_some_and(|added| !added.is_empty())
    );
    assert!(
        files[0].get("sections_added").is_none(),
        "no backfill by default (empty sections_added omitted): {files:?}"
    );
    let legacy_text = fs::read_to_string(doc_path(&vault.root, "legacy"))?;
    assert!(
        !legacy_text.contains("## Summary"),
        "body untouched: {legacy_text}"
    );
    assert!(legacy_text.contains("Plain body."), "body preserved");

    // Re-import is a no-op; a missing path errors per-file, not globally.
    let again = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["knowledge/legacy.md", "nope.md"]}))),
        )
        .await?;
    let files = again.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "already_doc", "{files:?}");
    assert_eq!(files[1]["outcome"], "error", "{files:?}");
    assert!(
        files[1]["error"]
            .as_str()
            .is_some_and(|error| error.contains("nope.md")),
        "{files:?}"
    );

    // With skeleton_only, the missing required sections of the typed
    // doc are backfilled as bare headings and listed in the result.
    // Re-read the version because the previous import already wrote the
    // file.
    let typed_version_after = mcp_doc_version(&client, "docs/knowledge/typed.md").await;
    let backfill = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["knowledge/typed.md"],
                "skeleton_only": true,
                "expect_version": typed_version_after,
            }))),
        )
        .await?;
    let files = backfill.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "converted", "{files:?}");
    let sections = files[0]["sections_added"]
        .as_array()
        .expect("sections_added array")
        .clone();
    let section_names: Vec<&str> = sections.iter().filter_map(|value| value.as_str()).collect();
    for required in ["Summary", "Context", "Details", "Related"] {
        assert!(
            section_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(required)),
            "missing {required} in {section_names:?}"
        );
    }
    let typed_text = fs::read_to_string(doc_path(&vault.root, "typed"))?;
    assert!(
        typed_text.contains("## Summary"),
        "backfilled: {typed_text}"
    );
    assert!(
        !typed_text.contains("<2-4 sentences") && !typed_text.contains("why this note exists"),
        "skeleton-only never inserts template placeholder prose: {typed_text}"
    );

    // raw imports as the shape-free caliber: no sections, no prose.
    fs::write(
        doc_path(&vault.root, "shape-free"),
        "# Shape free\n\nArbitrary text.\n",
    )?;
    let raw = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["shape-free.md"], "raw": true}))),
        )
        .await?;
    let files = raw.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "converted", "{files:?}");
    assert_eq!(files[0]["doc_type"], "raw", "{files:?}");
    let raw_text = fs::read_to_string(doc_path(&vault.root, "shape-free"))?;
    assert!(raw_text.contains("type: \"raw\""), "{raw_text}");
    assert!(
        !raw_text.contains("## Summary"),
        "raw is shape-free: {raw_text}"
    );

    // dry_run reports without writing.
    let before = fs::read(doc_path(&vault.root, "typed"))?;
    let dry = client
        .call_tool(
            CallToolRequestParams::new("doc_import").with_arguments(args(&json!({
                "paths": ["knowledge/legacy.md"],
                "dry_run": true,
                "skeleton_only": true
            }))),
        )
        .await?;
    let files = dry.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(files[0]["outcome"], "converted", "{files:?}");
    assert_eq!(
        fs::read(doc_path(&vault.root, "typed"))?,
        before,
        "dry-run must not write"
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// doc_rename: the tool requires
// a caller `version`, validates it before any rename or inbound-link
// rewrite, and rewrites every inbound wikilink/markdown_link
// atomically. Stale inbound-link files abort the rename.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doc_rename_rejects_missing_version() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("rename-missing"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Lonely",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );

    // Missing version is rejected with a loud error and the doc stays
    // at its original path.
    let bad = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "lonely.md",
                "new_stem": "renamed",
            }))),
        )
        .await?;
    assert!(
        bad.is_error.unwrap_or(false),
        "missing version must surface isError"
    );
    let message = first_text(&bad);
    assert!(
        message.contains("version"),
        "missing-version error must mention version: {message}"
    );
    assert!(
        doc_path(&vault.root, "lonely").is_file(),
        "no rename must happen on missing version"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_rename_succeeds_and_rewrites_inbound_wikilinks() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("rename-success"), "TEST")?;
    // A registered file is an inbound source too: it is content the reader
    // can reach and its links must survive the rename exactly as a
    // docs-tree doc's do — including every byte outside the link.
    let registered = vault.root.join("README.md");
    let registered_before = "---\ntitle: Repository front door\n---\n\n\
# Front door\n\nStart at [[anchor]].\n"
        .to_string();
    fs::write(&registered, &registered_before)?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // Anchor with version captured up-front.
    let anchor = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
            }))),
        )
        .await?;
    assert!(!anchor.is_error.unwrap_or(false), "{}", first_text(&anchor));
    let anchor_version = mcp_doc_version(&client, "anchor.md").await;

    // Two inbound docs link to the anchor.
    for title in ["Source A", "Source B"] {
        let body = format!("# {title}\n\nlinks to [[anchor]]\n");
        let body_arg = body.as_str();
        let created = client
            .call_tool(
                CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                    "doc_type": "doc",
                    "title": title,
                    "body": body_arg,
                }))),
            )
            .await?;
        assert!(
            !created.is_error.unwrap_or(false),
            "{}",
            first_text(&created)
        );
    }

    let rename = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor.md",
                "new_stem": "renamed-anchor",
                "expect_version": anchor_version,
            }))),
        )
        .await?;
    assert!(
        !rename.is_error.unwrap_or(false),
        "rename must succeed: {}",
        first_text(&rename)
    );
    let json = rename.structured_content.expect("structured content");
    assert_eq!(json["changed"], json!(true));
    assert!(
        json["to"]
            .as_str()
            .unwrap_or_default()
            .contains("renamed-anchor"),
        "to path carries the new stem: {json:?}"
    );
    // The result carries the post-rename verification report.
    let verification = &json["verification"];
    assert_eq!(verification["changed"], json!(true));
    assert_eq!(verification["reparse_ok"], json!(true));
    assert_eq!(verification["files_unresolved"], json!(0));
    assert_eq!(verification["all_resolved"], json!(true));
    assert_eq!(verification["new_lint_findings"], json!(0));
    let touched = verification["touched"].as_array().expect("touched array");
    let names: Vec<&str> = touched.iter().filter_map(|t| t.as_str()).collect();
    assert!(
        names.iter().any(|n| n.ends_with("renamed-anchor.md")),
        "touched names the renamed doc: {names:?}"
    );
    for stem in ["source-a.md", "source-b.md", "README.md"] {
        assert!(
            names.iter().any(|n| n.ends_with(stem)),
            "touched names the inbound {stem}: {names:?}"
        );
    }
    assert!(
        doc_path(&vault.root, "renamed-anchor").is_file(),
        "new path must hold the renamed doc"
    );
    assert!(
        !doc_path(&vault.root, "anchor").is_file(),
        "old path must be gone"
    );

    // Inbound links rewritten to the new stem and still resolve.
    for stem in ["source-a", "source-b"] {
        let text = fs::read_to_string(doc_path(&vault.root, stem))?;
        assert!(
            text.contains("[[renamed-anchor]]"),
            "inbound link must rewrite to the new stem: {text}"
        );
        assert!(
            !text.contains("[[anchor]]"),
            "old stem must be gone from inbound: {text}"
        );
    }

    // Transport parity with the core byte-identity contract: the registered
    // file's link is the only changed sequence, the frontmatter is kept
    // verbatim, and the boundary injects no managed block.
    let registered_after = fs::read_to_string(&registered)?;
    assert_eq!(
        registered_after,
        registered_before.replace("[[anchor]]", "[[renamed-anchor]]"),
        "only the wikilink bytes of the registered inbound file may change"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_rename_serves_path_and_registered_targets_over_mcp() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("rename-path-registered"), "TEST")?;
    let readme = vault.root.join("README.md");
    let body = "# Readme\n\nBody prose.\n";
    fs::write(&readme, body)?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let anchor_version = mcp_doc_version(&client, "anchor.md").await;
    let moved = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor.md",
                "path": "docs/custom/placed.md",
                "expect_version": anchor_version,
            }))),
        )
        .await?;
    assert!(
        !moved.is_error.unwrap_or(false),
        "rename --path must succeed: {}",
        first_text(&moved)
    );
    let json = moved.structured_content.expect("structured content");
    assert_eq!(json["changed"], json!(true));
    assert!(
        json["to"]
            .as_str()
            .unwrap_or_default()
            .contains("docs/custom/placed.md"),
        "the explicit path is the destination: {json:?}"
    );
    assert!(vault.root.join("docs/custom/placed.md").is_file());
    assert!(!doc_path(&vault.root, "anchor").is_file());

    let linker = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Linker",
                "body": "# Linker\n\n[Readme](../../README.md)\n",
            }))),
        )
        .await?;
    assert!(!linker.is_error.unwrap_or(false), "{}", first_text(&linker));
    let readme_version = mcp_doc_version(&client, "./README.md").await;
    let both = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "README.md",
                "new_stem": "contributing",
                "path": "CONTRIBUTING.md",
                "expect_version": readme_version,
            }))),
        )
        .await?;
    assert!(
        both.is_error.unwrap_or(false),
        "both destinations are refused"
    );
    assert!(
        first_text(&both).contains("not both"),
        "the refusal states mutual exclusion: {}",
        first_text(&both)
    );

    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "README.md",
                "path": "CONTRIBUTING.md",
                "expect_version": readme_version,
            }))),
        )
        .await?;
    assert!(
        !renamed.is_error.unwrap_or(false),
        "registered rename: {}",
        first_text(&renamed)
    );
    let json = renamed.structured_content.expect("structured content");
    assert_eq!(json["changed"], json!(true));
    assert_eq!(json["id"], json!(""), "a registered move carries no doc id");
    let verification = &json["verification"];
    assert_eq!(verification["reparse_ok"], json!(true));
    assert_eq!(verification["files_unresolved"], json!(0));
    assert_eq!(verification["all_resolved"], json!(true));
    let linker_text = fs::read_to_string(doc_path(&vault.root, "linker"))?;
    assert!(
        linker_text.contains("[Readme](../../CONTRIBUTING.md)"),
        "the inbound link is repaired: {linker_text}"
    );
    assert!(vault.root.join("CONTRIBUTING.md").is_file());
    assert!(!vault.root.join("README.md").exists());
    assert_eq!(
        fs::read_to_string(vault.root.join("CONTRIBUTING.md"))?,
        body
    );
    let config_after = fs::read_to_string(&config_path)?;
    assert!(
        config_after.contains("CONTRIBUTING.md: raw"),
        "{config_after}"
    );
    assert!(!config_after.contains("README.md"), "{config_after}");

    let boundary = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "CONTRIBUTING.md",
                "path": "docs/knowledge/contributing.md",
                "expect_version": mcp_doc_version(&client, "./CONTRIBUTING.md").await,
            }))),
        )
        .await?;
    assert!(
        boundary.is_error.unwrap_or(false),
        "a boundary crossing is refused"
    );
    let message = first_text(&boundary);
    for wanted in [
        "register",
        "frontmatter",
        "doc unmanage",
        "git mv",
        "doc import",
    ] {
        assert!(
            message.contains(wanted),
            "the refusal names `{wanted}`: {message}"
        );
    }
    assert!(vault.root.join("CONTRIBUTING.md").is_file());
    teardown(server_handle, client).await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn doc_rename_registered_partial_move_reports_the_register_condition() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let vault = Vault::init(&temp_vault("rename-registered-partial"), "TEST")?;
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nBody prose.\n")?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )?;
    fs::create_dir_all(vault.root.join(".nask/locks"))?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = mcp_doc_version(&client, "./README.md").await;
    let nask_dir = vault.root.join(".nask");
    let mut permissions = fs::metadata(&nask_dir)?.permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&nask_dir, permissions)?;
    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "README.md",
                "new_stem": "contributing",
                "expect_version": version,
            }))),
        )
        .await;
    let mut permissions = fs::metadata(&nask_dir)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&nask_dir, permissions)?;
    let renamed = renamed?;

    assert_eq!(
        renamed.is_error,
        Some(true),
        "a partial move is surfaced as an error: {}",
        first_text(&renamed)
    );
    let text = first_text(&renamed);
    assert!(
        text.contains("old key is stale"),
        "the register condition is stated: {text}"
    );
    assert!(
        text.contains("nask vault doctor"),
        "the notice points at doctor: {text}"
    );
    let payload = renamed
        .structured_content
        .expect("the partial result carries its structured report");
    assert_eq!(payload["committed"], json!(true));
    assert_eq!(payload["complete"], json!(false));
    assert_eq!(payload["completed"], json!(["moved"]));
    assert!(
        payload.get("applied").is_none(),
        "a partial move never rides the applied:false envelope: {payload}"
    );
    assert!(
        vault.root.join("contributing.md").is_file(),
        "the file moved"
    );
    assert!(!readme.exists());
    let config_after = fs::read_to_string(&config_path)?;
    assert!(
        config_after.contains("README.md: raw"),
        "the old key stays declared: {config_after}"
    );
    assert!(
        !config_after.contains("contributing.md"),
        "the new key was never declared: {config_after}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn doc_rename_reports_no_change_for_a_no_op_under_a_symlinked_docs_root() -> anyhow::Result<()>
{
    // The write path is resolved while the destination the transaction
    // reports is the walked address, so a no-op's two spellings differ.
    // Comparing the resolved read path with the walked outcome reports a
    // change that did not happen and two addresses for one file; the
    // surface's contract is `changed: false` with `from == to`.
    let root = temp_vault("rename-noop-symlinked");
    let vault = Vault::init(&root, "TEST")?;
    let created = doc::create_doc(&vault, "doc", "Alpha", None)?;
    let walked = created.path.clone();
    let storage = vault.root.join("storage");
    fs::rename(vault.docs_dir(), &storage)?;
    std::os::unix::fs::symlink(&storage, vault.docs_dir())?;
    let before = fs::read(&walked)?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = mcp_doc_version(&client, "alpha.md").await;
    let rename = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "alpha.md",
                "new_stem": "alpha",
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !rename.is_error.unwrap_or(false),
        "a no-op rename is not an error: {}",
        first_text(&rename)
    );
    let json = rename.structured_content.expect("structured content");
    assert_eq!(
        json["changed"],
        json!(false),
        "a no-op changes nothing: {json:?}"
    );
    assert_eq!(
        json["from"], json["to"],
        "a no-op reports one address for one file: {json:?}"
    );
    assert_eq!(
        json["verification"]["changed"],
        json!(false),
        "the report is of the same document at the same address: {json:?}"
    );
    assert_eq!(fs::read(&walked)?, before, "the document is byte-identical");
    // The explicit destination route resolves against the vault root, so
    // the symlinked docs component is refused there while the derived
    // default served the same vault.
    let path_version = mcp_doc_version(&client, "alpha.md").await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "alpha.md",
                "path": "docs/moved/alpha.md",
                "expect_version": path_version,
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "the explicit --path route refuses a symlinked docs component"
    );
    let message = first_text(&refused);
    assert!(
        message.contains("symlink") && message.contains("docs"),
        "the refusal names the symlinked component: {message}"
    );
    assert_eq!(fs::read(&walked)?, before, "the document is byte-identical");
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_rename_rejects_unsafe_new_stem() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("rename-unsafe"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Lonely",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let version = mcp_doc_version(&client, "lonely.md").await;

    let bad = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "lonely.md",
                "new_stem": "Unsafe Stem!",
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        bad.is_error.unwrap_or(false),
        "unsafe stem must surface isError"
    );
    let message = first_text(&bad);
    // The dedicated caller-input variant: the error
    // message carries "invalid new stem", not the stale-version
    // wording ("you sent X, current is Y"), which is
    // reserved for caller-token vs current-doc mismatches.
    assert!(
        message.contains("invalid new stem"),
        "unsafe stem must surface the InvalidStem variant: {message}"
    );
    assert!(
        !message.contains("stale snapshot version"),
        "unsafe stem must NOT surface the StaleVersion variant: {message}"
    );
    assert!(
        doc_path(&vault.root, "lonely").is_file(),
        "no rename on unsafe stem"
    );
    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// doc_rename inbound-link rewrites (MCP integration): the rewriter must
// preserve whitespace inside wikilink targets and markdown link
// labels/URIs, and a stale inbound file must abort the rename with no
// partial moves. The core regressions cover the seam; these tests
// prove the MCP boundary wires the seam correctly.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doc_rename_preserves_whitespace_in_inbound_links() -> anyhow::Result<()> {
    // The rewriter must preserve the original byte layout
    // when wikilink targets and markdown-link labels/URIs contain
    // internal whitespace — only the trimmed target/URI substring is
    // replaced.
    let vault = Vault::init(&temp_vault("rename-ws"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let anchor = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
            }))),
        )
        .await?;
    assert!(!anchor.is_error.unwrap_or(false), "{}", first_text(&anchor));
    let anchor_version = mcp_doc_version(&client, "anchor.md").await;

    // Inbound file with whitespace in every position the previous
    // byte-offset arithmetic got wrong.
    let inbound_body = "\
# Inbound

links to [[  anchor  ]] and [[  anchor  |  display  ]].

markdown links: [  hello  ](  anchor.md  ) and [  hi  ](  anchor.md  \"a title\").
";
    let inbound_create = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Inbound",
                "body": inbound_body,
            }))),
        )
        .await?;
    assert!(
        !inbound_create.is_error.unwrap_or(false),
        "{}",
        first_text(&inbound_create)
    );

    let rename = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor.md",
                "new_stem": "renamed-anchor",
                "expect_version": anchor_version,
            }))),
        )
        .await?;
    assert!(
        !rename.is_error.unwrap_or(false),
        "rename must succeed: {}",
        first_text(&rename)
    );

    let inbound_text = fs::read_to_string(doc_path(&vault.root, "inbound"))?;
    assert!(
        inbound_text.contains("[[  renamed-anchor  ]]"),
        "whitespace inside wikilink target preserved: {inbound_text}"
    );
    assert!(
        inbound_text.contains("[[  renamed-anchor  |  display  ]]"),
        "whitespace around wikilink alias preserved: {inbound_text}"
    );
    assert!(
        inbound_text.contains("[  hello  ](  ./renamed-anchor.md  )"),
        "whitespace inside markdown label and URI preserved: {inbound_text}"
    );
    assert!(
        inbound_text.contains("[  hi  ](  ./renamed-anchor.md  \"a title\")"),
        "whitespace + title preserved: {inbound_text}"
    );
    assert!(
        !inbound_text.contains("[[anchor]]"),
        "old stem must be gone: {inbound_text}"
    );
    assert!(
        !inbound_text.contains("](anchor.md)"),
        "old URI form must be gone: {inbound_text}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_rename_aborts_when_inbound_file_is_externally_mutated() -> anyhow::Result<()> {
    // The seam's per-file checked write aborts the rename
    // when an inbound file's bytes change between the version
    // snapshot and the write. At the MCP boundary we assert the error
    // surface contract: when the anchor's captured version is stale,
    // the tool surfaces `isError: true` with a stale-version message,
    // and the anchor doc stays at its original path. The focused
    // inbound-file race is covered by the core regression
    // `doc_rename_aborts_when_inbound_file_is_externally_mutated`.
    let vault = Vault::init(&temp_vault("rename-abort"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let anchor_version = mcp_doc_version(&client, "anchor.md").await;

    // External mutation invalidates the captured anchor version.
    let anchor_path = doc_path(&vault.root, "anchor");
    let original = fs::read_to_string(&anchor_path)?;
    fs::write(&anchor_path, original.replace("body", "external edit"))?;

    let bad = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor.md",
                "new_stem": "renamed-anchor",
                "expect_version": anchor_version,
            }))),
        )
        .await?;
    assert!(
        bad.is_error.unwrap_or(false),
        "stale anchor version must surface isError"
    );
    let message = first_text(&bad);
    assert!(
        message.contains("stale"),
        "stale-version error must mention stale: {message}"
    );
    assert!(
        message.contains("re-read"),
        "stale-version error must mention re-read: {message}"
    );
    assert!(
        anchor_path.is_file(),
        "no rename must happen on stale anchor version"
    );
    assert!(
        !doc_path(&vault.root, "renamed-anchor").is_file(),
        "new path must NOT exist on abort"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_category_set_rewrites_a_self_reference_and_lands() -> anyhow::Result<()> {
    // A research note that names itself by path cannot be moved between
    // categories unless the final write carries the rewritten body and a
    // token that matches the bytes the batch just wrote.
    let vault = Vault::init(&temp_vault("category-self-ref"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Self Note",
                "category": "standards"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let source = vault.docs_dir().join("research/standards/self-note.md");
    let text = fs::read_to_string(&source)?;
    fs::write(
        &source,
        format!("{text}- [[docs/research/standards/self-note]]\n"),
    )?;

    let version = read_version(&client, &id).await?;
    let set = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "category_set", "category": "projects"}]),
        false,
    )
    .await?;
    assert!(
        !set.is_error.unwrap_or(false),
        "a self-referencing category move must land: {}",
        first_text(&set)
    );

    let moved = vault.docs_dir().join("research/projects/self-note.md");
    assert!(moved.is_file(), "the document moved");
    assert!(!source.exists(), "no copy is left at the source");
    let moved_text = fs::read_to_string(&moved)?;
    assert!(
        moved_text.contains("[[docs/research/projects/self-note]]"),
        "the self reference moved with the document: {moved_text}"
    );
    assert!(
        moved_text.contains("category: \"projects\""),
        "the category field landed with the move: {moved_text}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// A docs-tree doc whose managed `## Comments` span carries `reference`
/// verbatim — the shape whose link the move may never rewrite.
fn write_comment_span_linker(vault: &Vault, rel: &str, id: &str, reference: &str) {
    let section = nask_core::comment::comment_add(
        "",
        reference,
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .expect("build the comment section")
    .text;
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(
        &path,
        format!(
            "---\nid: {id}\ntype: doc\ntitle: Comment Span\ncreated: 2026-01-01T00:00:00Z\n\
             updated: 2026-01-01T00:00:00Z\n---\n\n# Comment Span\n\n## Summary\n\ns\n\n{section}"
        ),
    )
    .expect("write the linker");
}

#[tokio::test]
async fn edit_category_set_reports_the_reference_states_non_exclusively() -> anyhow::Result<()> {
    // The category move carries the same non-exclusive account the rename
    // does, on the same wire object: `structuredContent.verification`.
    // Table-driven over the reachable states; a failed link check is an
    // `isError` result carrying the payload, never the `applied:false`
    // envelope.
    let rows = [
        ("protected-only", 0usize, 1usize),
        ("mixed doc", 1, 1),
        ("id-only", 0, 0),
    ];
    for (name, resolved, unresolved) in rows {
        let vault = Vault::init(
            &temp_vault(&format!("category-report-{}", name.replace(' ', "-"))),
            "TEST",
        )?;
        let note = doc::create_doc_with(
            &vault,
            "research-note",
            "Span Target",
            None,
            Some("tooling"),
        )?;
        let note_id = note.field_str("id").expect("the note carries an id");
        let span_linker = doc_path(&vault.root, "span-only-linker");
        let span_before = match name {
            "protected-only" => {
                write_comment_span_linker(
                    &vault,
                    "docs/span-only-linker.md",
                    "TEST-mcp001",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
                Some(fs::read(&span_linker)?)
            }
            "mixed doc" => {
                doc::create_doc_with(
                    &vault,
                    "doc",
                    "Planned Linker",
                    Some(
                        "# Planned Linker\n\n- [Span Target](docs/research/tooling/span-target.md)\n",
                    ),
                    None::<&str>,
                )?;
                write_comment_span_linker(
                    &vault,
                    "docs/span-only-linker.md",
                    "TEST-mcp002",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
                Some(fs::read(&span_linker)?)
            }
            _ => {
                doc::create_doc_with(
                    &vault,
                    "doc",
                    "Id Linker",
                    Some(&format!("# Id Linker\n\n- [[{note_id}]]\n")),
                    None::<&str>,
                )?;
                None
            }
        };

        let (server_handle, client) = spawn_server(vault.clone()).await;
        let version = read_version(&client, &note_id).await?;
        let set = call_edit_elements(
            &client,
            &note_id,
            &version,
            json!([{"op": "category_set", "category": "projects"}]),
            false,
        )
        .await?;

        assert_eq!(
            set.is_error,
            Some(unresolved > 0),
            "{name}: a failed link check is an error result: {}",
            first_text(&set)
        );
        let payload = set
            .structured_content
            .as_ref()
            .expect("the move carries its payload");
        assert!(
            payload.get("elements").is_some() && payload.get("version").is_some(),
            "{name}: the unified result fields keep their shape: {payload}"
        );
        let report = payload
            .get("verification")
            .unwrap_or_else(|| panic!("{name}: the move carries its report: {payload}"));
        assert_eq!(
            report["files_resolved"],
            json!(resolved),
            "{name}: {report}"
        );
        assert_eq!(
            report["files_unresolved"],
            json!(unresolved),
            "{name}: {report}"
        );
        let incomplete = report.get("verification_incomplete").is_some();
        assert_eq!(
            report["all_resolved"],
            json!(unresolved == 0 && !incomplete),
            "{name}: all_resolved mirrors the account: {report}"
        );
        // The wire object is the report itself — the same shape the rename
        // surface returns, never a bespoke summary.
        let keys: std::collections::BTreeSet<&str> = report
            .as_object()
            .expect("the report is an object")
            .keys()
            .map(String::as_str)
            .collect();
        for key in [
            "changed",
            "touched",
            "reparse_ok",
            "new_lint_findings",
            "files_resolved",
            "files_unresolved",
            "unresolved",
            "all_resolved",
            "protected_touched",
            "history_appended",
        ] {
            assert!(
                keys.contains(key),
                "{name}: the report carries {key}: {report}"
            );
        }
        if let Some(before) = span_before {
            assert_eq!(
                fs::read(&span_linker)?,
                before,
                "{name}: the managed span stays byte-identical"
            );
            assert!(
                report["unresolved"]
                    .as_array()
                    .is_some_and(|files| files.contains(&json!("docs/span-only-linker.md"))),
                "{name}: the report names the protected file: {report}"
            );
            assert!(
                first_text(&set).contains("the move committed")
                    && first_text(&set).contains("docs/span-only-linker.md"),
                "{name}: the notice states the committed move and names the file: {}",
                first_text(&set)
            );
        } else {
            assert_eq!(
                report["unresolved"],
                json!([]),
                "{name}: an id reference appears in neither list: {report}"
            );
        }
        assert!(
            vault
                .docs_dir()
                .join("research/projects/span-target.md")
                .is_file(),
            "{name}: the move landed"
        );
        teardown(server_handle, client).await;
    }
    Ok(())
}

/// A research note at `docs/research/tooling/forward-note.md` whose
/// `## Related` list carries a source-relative link to `neighbour.md`
/// beside it, and whose managed `## Comments` section carries a copy of the
/// same destination.
fn write_forward_linked_note(vault: &Vault) -> anyhow::Result<()> {
    let dir = vault.root.join("docs/research/tooling");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("neighbour.md"),
        "---\nid: NASK-nbr902\ntype: doc\ntitle: Neighbour\ncreated: 2026-01-01T00:00:00Z\n\
         updated: 2026-01-01T00:00:00Z\n---\n\n# Neighbour\n",
    )?;
    let section = nask_core::comment::comment_add(
        "",
        "[Neighbour copy](neighbour.md)",
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .expect("build the comment section")
    .text;
    fs::write(
        dir.join("forward-note.md"),
        format!(
            "---\nid: NASK-fwd902\ntype: research-note\ntitle: Forward Note\n\
             category: tooling\ncreated: 2026-01-01T00:00:00Z\n\
             updated: 2026-01-01T00:00:00Z\n---\n\n\
             ## Forward Note\n\n### Summary\n\ns\n\n### Research Questions\n\nq\n\n\
             ### Methodology\n\nm\n\n### Findings\n\nf\n\n### Recommendations\n\nr\n\n\
             ### Trade-offs\n\nt\n\n### Open Questions\n\no\n\n### Sources\n\nsrc\n\n\
             ## Related\n\n- [Neighbour](neighbour.md)\n\n{section}"
        ),
    )?;
    Ok(())
}

#[tokio::test]
async fn edit_category_set_names_the_moved_document_unresolved_with_the_exact_notice()
-> anyhow::Result<()> {
    // The category move re-anchors the moved body's forward links in the
    // same write; the managed `## Comments` copy keeps its bytes, so the
    // MOVED DOCUMENT itself is the unresolved file — at its destination.
    // The wire payload and the result text both say so.
    let vault = Vault::init(&temp_vault("category-forward-reanchor"), "TEST")?;
    write_forward_linked_note(&vault)?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, "forward-note").await?;
    let set = call_edit_elements(
        &client,
        "forward-note",
        &version,
        json!([{"op": "category_set", "category": "projects"}]),
        false,
    )
    .await?;

    assert_eq!(
        set.is_error,
        Some(true),
        "a failed link check is an error result: {}",
        first_text(&set)
    );
    let payload = set
        .structured_content
        .as_ref()
        .expect("the move carries its payload");
    let report = payload
        .get("verification")
        .unwrap_or_else(|| panic!("the move carries its report: {payload}"));
    assert_eq!(report["files_resolved"], json!(0), "{report}");
    assert_eq!(report["files_unresolved"], json!(1), "{report}");
    assert_eq!(
        report["unresolved"],
        json!(["docs/research/projects/forward-note.md"]),
        "the moved document is named once, at its destination: {report}"
    );
    assert_eq!(report["all_resolved"], json!(false), "{report}");
    let landed = vault.docs_dir().join("research/projects/forward-note.md");
    let expected = "the move committed: the document is at \
                    docs/research/projects/forward-note.md; these files still carry a \
                    reference the move could not rewrite: \
                    docs/research/projects/forward-note.md";
    assert_eq!(
        first_text(&set),
        expected,
        "the notice is exact and direction-neutral"
    );
    assert!(
        !first_text(&set).contains(&vault.root.display().to_string()),
        "the notice names no absolute vault root"
    );
    let text = fs::read_to_string(&landed)?;
    assert!(
        text.contains("- [Neighbour](../tooling/neighbour.md)"),
        "the writable forward link is re-anchored: {text}"
    );
    assert!(
        text.contains("[Neighbour copy](neighbour.md)"),
        "the managed comment copy stays byte-identical: {text}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_category_set_preserves_a_stem_reference_in_a_masked_span() -> anyhow::Result<()> {
    // A category move never changes the stem, so a stem-spelled reference
    // inside a managed `## Comments` span still names the document after
    // the move. The wire report carries that preserved membership: the
    // file is in neither list, the result is not an error, and every byte
    // of the span survives.
    let vault = Vault::init(&temp_vault("category-report-stem-in-span"), "TEST")?;
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Span Target",
        None,
        Some("tooling"),
    )?;
    let note_id = note.field_str("id").expect("the note carries an id");
    write_comment_span_linker(
        &vault,
        "docs/span-only-linker.md",
        "TEST-mcp101",
        "See [[span-target]] for details.",
    );
    let span_linker = doc_path(&vault.root, "span-only-linker");
    let before = fs::read(&span_linker)?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, &note_id).await?;
    let set = call_edit_elements(
        &client,
        &note_id,
        &version,
        json!([{"op": "category_set", "category": "projects"}]),
        false,
    )
    .await?;

    assert_eq!(
        set.is_error,
        Some(false),
        "a preserved reference is not an error result: {}",
        first_text(&set)
    );
    let payload = set
        .structured_content
        .as_ref()
        .expect("the move carries its payload");
    let report = payload
        .get("verification")
        .unwrap_or_else(|| panic!("the move carries its report: {payload}"));
    assert_eq!(report["files_resolved"], json!(0), "{report}");
    assert_eq!(report["files_unresolved"], json!(0), "{report}");
    assert_eq!(report["all_resolved"], json!(true), "{report}");
    assert_eq!(report["unresolved"], json!([]), "{report}");
    assert_eq!(
        fs::read(&span_linker)?,
        before,
        "the managed span stays byte-identical"
    );
    assert!(
        !first_text(&set).contains("the move committed"),
        "a clean account carries no notice: {}",
        first_text(&set)
    );
    assert!(
        vault
            .docs_dir()
            .join("research/projects/span-target.md")
            .is_file(),
        "the move landed"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// Break one planned inbound file the moment the rename's destination
/// appears: the post-move report then sees a committed rename whose
/// planned file no longer resolves — the contract violation the notice
/// exists for.
fn break_a_planned_linker_when_the_destination_appears(
    destination: std::path::PathBuf,
    linker: std::path::PathBuf,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if destination.try_exists().unwrap_or(false) {
                if let Ok(text) = fs::read_to_string(&linker) {
                    let broken = text.replace("[[anchor-new]]", "[[no-such-doc]]");
                    if broken != text {
                        let _ = fs::write(&linker, broken);
                    }
                }
                return;
            }
        }
    })
}

#[tokio::test]
async fn doc_rename_reports_a_committed_rename_that_left_a_reference_unresolved()
-> anyhow::Result<()> {
    // The rename commits, then one planned inbound file stops resolving.
    // The result must say the rename committed, carry the structured
    // verification with the unresolved file, and never claim the mutation
    // was not applied.
    for attempt in 0..3 {
        let vault = Vault::init(&temp_vault(&format!("rename-committed-{attempt}")), "TEST")?;
        let anchor = doc::create_doc_with(
            &vault,
            "doc",
            "Anchor",
            Some("# Anchor\n\nbody\n"),
            None::<&str>,
        )?;
        for index in 0..120 {
            doc::create_doc_with(
                &vault,
                "doc",
                &format!("Linker {index:03}"),
                Some(&format!("# Linker {index:03}\n\n[[anchor]]\n")),
                None::<&str>,
            )?;
        }
        let (server_handle, client) = spawn_server(vault.clone()).await;
        let version = read_version(&client, "anchor").await?;
        let destination = anchor
            .path
            .parent()
            .expect("the anchor has a directory")
            .join("anchor-new.md");
        let watcher = break_a_planned_linker_when_the_destination_appears(
            destination,
            doc_path(&vault.root, "linker-000"),
        );

        let renamed = client
            .call_tool(
                CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                    "id": "anchor",
                    "new_stem": "anchor-new",
                    "expect_version": version
                }))),
            )
            .await?;
        watcher.join().ok();

        assert!(
            renamed.is_error != Some(true) || renamed.structured_content.is_some(),
            "a committed rename must carry its structured verification, not a bare \
             rejection envelope: {}",
            first_text(&renamed)
        );
        let verification = renamed
            .structured_content
            .as_ref()
            .map_or_default(|content| content["verification"].clone());
        if verification["all_resolved"] != json!(false) {
            // The watcher lost the race; the vault is spent, so retry in a
            // fresh one rather than asserting on a clean run.
            teardown(server_handle, client).await;
            assert!(
                attempt != 2,
                "the fixture never produced a post-commit contract violation"
            );
            continue;
        }

        assert_eq!(
            renamed.is_error,
            Some(true),
            "a committed rename with an unresolved reference is surfaced as an error"
        );
        let text = first_text(&renamed);
        assert!(
            text.contains("the rename committed"),
            "the message states the commit: {text}"
        );
        assert!(
            text.contains("anchor-new.md"),
            "the message names the new path: {text}"
        );
        assert!(
            text.contains("docs/knowledge/linker-000.md"),
            "the message names the unresolved file: {text}"
        );
        assert!(
            !text.contains("\"applied\":false"),
            "a committed mutation is never reported as not applied: {text}"
        );
        let renamed_json = renamed.structured_content.expect("structured content");
        assert_eq!(
            renamed_json["changed"],
            json!(true),
            "the structured result reports the committed rename: {renamed_json:?}"
        );
        assert_eq!(
            renamed_json["to"],
            json!(nask_core::graph::vault_relative_path(
                &vault,
                &doc_path(&vault.root, "anchor-new")
            ))
        );
        let unresolved = renamed_json["verification"]["unresolved"]
            .as_array()
            .expect("the verification names the unresolved files");
        assert!(
            unresolved
                .iter()
                .any(|path| path == "docs/knowledge/linker-000.md"),
            "the verification carries the unresolved file: {unresolved:?}"
        );
        teardown(server_handle, client).await;
        return Ok(());
    }
    Ok(())
}

#[tokio::test]
async fn doc_rename_counts_a_masked_comment_reference_unresolved() -> anyhow::Result<()> {
    // A managed comment span is masked by the graph, so the reference never
    // reaches the inbound set; the move may not rewrite it. The result must
    // count the file and fail — an `isError: false` with `all_resolved:
    // true` would claim a clean move that left a stale reference behind.
    let vault = Vault::init(&temp_vault("rename-masked-comment"), "TEST")?;
    doc::create_doc_with(&vault, "doc", "Anchor", None, None::<&str>)?;
    let linker = doc::create_doc_with(&vault, "doc", "Span Linker", None, None::<&str>)?;
    let section = nask_core::comment::comment_add(
        "",
        "See [[anchor]] for details.",
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )?
    .text;
    let text = fs::read_to_string(&linker.path)?;
    fs::write(&linker.path, format!("{text}\n{section}"))?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, "anchor").await?;
    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor",
                "new_stem": "anchor-new",
                "expect_version": version
            }))),
        )
        .await?;

    assert_eq!(
        renamed.is_error,
        Some(true),
        "a stale protected reference is surfaced as an error: {}",
        first_text(&renamed)
    );
    let payload = renamed
        .structured_content
        .expect("the committed result carries its structured verification");
    assert_eq!(payload["verification"]["files_unresolved"], json!(1));
    assert_eq!(
        payload["verification"]["unresolved"],
        json!(["docs/knowledge/span-linker.md"])
    );
    assert_eq!(payload["verification"]["all_resolved"], json!(false));
    assert!(
        payload["verification"].get("links_broken").is_none()
            && payload["verification"].get("links_ok").is_none(),
        "the file-labelled fields are the contract: {payload}"
    );
    assert!(
        payload.get("applied").is_none(),
        "a committed rename never rides the applied:false envelope: {payload}"
    );
    let span = fs::read_to_string(&linker.path)?;
    assert!(
        span.contains("See [[anchor]] for details."),
        "the managed comment stays verbatim: {span}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn doc_rename_reports_a_partial_move_when_the_landing_fails() -> anyhow::Result<()> {
    // The inbound batch commits before the move. A landing that then fails
    // must report the partial state as typed data — never an
    // `applied:false` envelope while the inbound files are rewritten.
    use std::os::unix::fs::PermissionsExt;

    let vault = Vault::init(&temp_vault("rename-partial-landing"), "TEST")?;
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  AGENTS.md: raw\n"),
    )?;
    fs::write(vault.root.join("AGENTS.md"), "See [[anchor]]\n")?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, "anchor").await?;
    let landing = anchor
        .path
        .parent()
        .expect("the anchor has a directory")
        .to_path_buf();
    let mut permissions = fs::metadata(&landing)?.permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&landing, permissions)?;
    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor",
                "new_stem": "anchor-new",
                "expect_version": version
            }))),
        )
        .await;
    let mut permissions = fs::metadata(&landing)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&landing, permissions)?;
    let renamed = renamed?;

    assert_eq!(
        renamed.is_error,
        Some(true),
        "a partial move is surfaced as an error: {}",
        first_text(&renamed)
    );
    let payload = renamed
        .structured_content
        .expect("the partial result carries its structured report");
    assert_eq!(payload["committed"], json!(true));
    assert_eq!(payload["complete"], json!(false));
    assert_eq!(payload["completed"], json!(["inbound_rewrites"]));
    assert_eq!(
        payload["from"],
        json!(nask_core::graph::vault_relative_path(
            &vault,
            &doc_path(&vault.root, "anchor")
        ))
    );
    assert_eq!(
        payload["to"],
        json!(nask_core::graph::vault_relative_path(
            &vault,
            &landing.join("anchor-new.md")
        )),
        "the destination the move was landing at is carried"
    );
    assert!(
        payload["version"]
            .as_str()
            .is_some_and(|version| version.starts_with("sha256:")),
        "the retry token is carried: {payload}"
    );
    assert!(
        payload.get("applied").is_none(),
        "a partial move never rides the applied:false envelope: {payload}"
    );
    assert!(
        doc_path(&vault.root, "anchor").is_file(),
        "the document never moved"
    );
    assert!(
        fs::read_to_string(vault.root.join("AGENTS.md"))?.contains("[[anchor-new]]"),
        "the inbound rewrite committed before the failure"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn a_partial_move_payload_renders_a_wrapped_io_cause_with_one_prefix() -> anyhow::Result<()> {
    // The batch's issue-keyed write is the failure: its directory is
    // read-only, so the cause is already rendered as `io error: ...` and a
    // second decoration would read `io error: io error:`. The payload
    // carries the cause once.
    use std::os::unix::fs::PermissionsExt;

    let vault = Vault::init(&temp_vault("rename-partial-io-prefix"), "TEST")?;
    doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )?;
    doc::create_doc_with(
        &vault,
        "doc",
        "Doc Linker",
        Some("# Doc Linker\n\n[[anchor]]\n"),
        None::<&str>,
    )?;
    let issue = nask_core::issue::create_issue(&vault, "Issue linker", Some("See [[anchor]]"))?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, "anchor").await?;
    let issue_dirs = issue_directories(&vault.root.join("issues"));
    assert!(
        !issue_dirs.is_empty(),
        "the issues tree carries directories"
    );
    for (path, _) in &issue_dirs {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o555);
        fs::set_permissions(path, permissions)?;
    }
    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor",
                "new_stem": "anchor-new",
                "expect_version": version
            }))),
        )
        .await;
    for (path, mode) in &issue_dirs {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(*mode);
        fs::set_permissions(path, permissions)?;
    }
    let renamed = renamed?;

    assert_eq!(
        renamed.is_error,
        Some(true),
        "a partial move is surfaced as an error: {}",
        first_text(&renamed)
    );
    let payload = renamed
        .structured_content
        .clone()
        .expect("the partial result carries its structured report");
    assert_eq!(payload["committed"], json!(true));
    assert_eq!(payload["complete"], json!(false));
    let error = payload["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the payload carries the cause: {payload}"));
    assert_eq!(
        error.matches("io error:").count(),
        1,
        "the cause is rendered once: {error}"
    );
    let text = first_text(&renamed);
    assert_eq!(
        text.matches("io error:").count(),
        1,
        "the result text renders the cause once: {text}"
    );
    assert!(
        payload.get("applied").is_none(),
        "a partial move never rides the applied:false envelope: {payload}"
    );
    assert!(
        doc_path(&vault.root, "anchor").is_file(),
        "the document never moved"
    );
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue.id)?.is_file(),
        "the issue the batch refused to write is still on disk"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// Every directory under `root`, deepest last, as `(path, old mode)`.
fn issue_directories(root: &std::path::Path) -> Vec<(std::path::PathBuf, u32)> {
    use std::os::unix::fs::PermissionsExt;
    fn walk(root: &std::path::Path, out: &mut Vec<(std::path::PathBuf, u32)>) {
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("issues entry").path();
            if path.is_dir() {
                walk(&path, out);
                out.push((
                    path.clone(),
                    fs::metadata(&path)
                        .expect("dir metadata")
                        .permissions()
                        .mode(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

#[tokio::test]
async fn a_zero_effect_failure_is_an_ordinary_rejection_on_the_mcp_transport() -> anyhow::Result<()>
{
    // Both arms, no observed write: the typed partial channel must not
    // appear. The payload is the ordinary tool error — no partial report.
    // Category arm: the destination "directory" is a regular file.
    let vault = Vault::init(&temp_vault("zero-effect-category"), "TEST")?;
    let note = doc::create_doc_with(&vault, "research-note", "Note", None, Some("projects"))?;
    let note_id = note.field_str("id").expect("the note carries an id");
    fs::write(vault.docs_dir().join("research/tooling"), "occupied\n")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, &note_id).await?;
    let moved = call_edit_elements(
        &client,
        &note_id,
        &version,
        json!([{"op": "category_set", "category": "tooling"}]),
        false,
    )
    .await?;
    assert_eq!(
        moved.is_error,
        Some(true),
        "the failure is an error result: {}",
        first_text(&moved)
    );
    assert!(
        moved
            .structured_content
            .as_ref()
            .is_none_or(|payload| payload.get("committed").is_none()),
        "no partial report rides a zero-effect failure: {:?}",
        moved.structured_content
    );
    assert!(
        !first_text(&moved).contains("did not complete"),
        "the text is the ordinary error: {}",
        first_text(&moved)
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn a_zero_effect_rename_failure_is_an_ordinary_rejection_on_the_mcp_transport()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let vault = Vault::init(&temp_vault("zero-effect-rename"), "TEST")?;
    let anchor = doc::create_doc_with(
        &vault,
        "doc",
        "Anchor",
        Some("# Anchor\n\nbody\n"),
        None::<&str>,
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, "anchor").await?;
    let landing = anchor
        .path
        .parent()
        .expect("the anchor has a directory")
        .to_path_buf();
    let mode = fs::metadata(&landing)?.permissions().mode();
    let mut permissions = fs::metadata(&landing)?.permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&landing, permissions)?;
    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "anchor",
                "new_stem": "anchor-new",
                "expect_version": version
            }))),
        )
        .await;
    let mut permissions = fs::metadata(&landing)?.permissions();
    permissions.set_mode(mode);
    fs::set_permissions(&landing, permissions)?;
    let renamed = renamed?;

    assert_eq!(
        renamed.is_error,
        Some(true),
        "the failure is an error result: {}",
        first_text(&renamed)
    );
    assert!(
        renamed
            .structured_content
            .as_ref()
            .is_none_or(|payload| payload.get("committed").is_none()),
        "no partial report rides a zero-effect failure: {:?}",
        renamed.structured_content
    );
    assert!(
        !first_text(&renamed).contains("did not complete"),
        "the text is the ordinary error: {}",
        first_text(&renamed)
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn a_degraded_noop_rename_names_the_reason_and_claims_no_commit() -> anyhow::Result<()> {
    // The report cannot verify (an unrelated non-UTF-8 Markdown file breaks
    // the vault graph). The no-op changed nothing, so the payload and the
    // result text name the reason and claim neither a commit nor a stale
    // file the report never checked.
    let vault = Vault::init(&temp_vault("rename-degraded-noop"), "TEST")?;
    doc::create_doc_with(
        &vault,
        "changelog",
        "Target",
        Some("# Target\n\nbody\n"),
        None::<&str>,
    )?;
    fs::write(doc_path(&vault.root, "broken"), [0x23, 0x20, 0xff, 0xfe])?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, "target").await?;
    let renamed = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": "target",
                "new_stem": "target",
                "expect_version": version
            }))),
        )
        .await?;

    assert_eq!(
        renamed.is_error,
        Some(true),
        "an unverifiable report stays an error result: {}",
        first_text(&renamed)
    );
    let payload = renamed
        .structured_content
        .clone()
        .expect("the report rides the payload");
    let report = payload
        .get("verification")
        .unwrap_or_else(|| panic!("the move carries its report: {payload}"));
    assert_eq!(report["changed"], json!(false), "{report}");
    assert_eq!(report["files_resolved"], json!(0), "{report}");
    assert_eq!(report["files_unresolved"], json!(0), "{report}");
    assert_eq!(report["unresolved"], json!([]), "{report}");
    assert_eq!(report["all_resolved"], json!(false), "{report}");
    assert!(
        report.get("verification_incomplete").is_some(),
        "the reason is carried: {report}"
    );
    let text = first_text(&renamed);
    assert!(
        text.contains("made no change") && text.contains("could not be completed"),
        "the text names the no-op and the reason: {text}"
    );
    assert!(
        !text.contains("committed") && !text.contains("still carry a reference"),
        "the text claims no commit and no stale file: {text}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_category_set_reports_a_partial_move_when_the_destination_cannot_be_created()
-> anyhow::Result<()> {
    // The delegated category move rewrites the inbound files before it
    // creates the destination directory. The edit tool must surface the
    // partial state as typed data, not as the batch-rejection envelope.
    let vault = Vault::init(&temp_vault("category-partial-dir"), "TEST")?;
    let note = doc::create_doc_with(&vault, "research-note", "Note", None, Some("projects"))?;
    let note_id = note.field_str("id").expect("the note carries an id");
    doc::create_doc_with(
        &vault,
        "doc",
        "Linker",
        Some("# Linker\n\n- [[docs/research/projects/note]]\n"),
        None::<&str>,
    )?;
    fs::write(vault.docs_dir().join("research/tooling"), "occupied\n")?;

    let (server_handle, client) = spawn_server(vault.clone()).await;
    let version = read_version(&client, &note_id).await?;
    let moved = call_edit_elements(
        &client,
        &note_id,
        &version,
        json!([{"op": "category_set", "category": "tooling"}]),
        false,
    )
    .await?;

    assert_eq!(
        moved.is_error,
        Some(true),
        "a partial move is surfaced as an error: {}",
        first_text(&moved)
    );
    let payload = moved
        .structured_content
        .expect("the partial result carries its structured report");
    assert_eq!(payload["committed"], json!(true));
    assert_eq!(payload["complete"], json!(false));
    assert_eq!(payload["completed"], json!(["inbound_rewrites"]));
    assert_eq!(
        payload["inbound"],
        json!({"written": 1, "planned": 1}),
        "the batch's observed progress is on the wire"
    );
    assert_eq!(
        payload["from"],
        json!(nask_core::graph::vault_relative_path(
            &vault,
            &vault.docs_dir().join("research/projects/note.md")
        ))
    );
    assert_eq!(
        payload["to"],
        json!(nask_core::graph::vault_relative_path(
            &vault,
            &vault.docs_dir().join("research/tooling/note.md")
        ))
    );
    assert!(
        payload["version"].as_str().is_some(),
        "the retry token is carried: {payload}"
    );
    assert!(
        payload.get("applied").is_none(),
        "a partial move never rides the applied:false envelope: {payload}"
    );
    assert!(
        vault.docs_dir().join("research/projects/note.md").is_file(),
        "the document never moved"
    );
    let linker = fs::read_to_string(doc_path(&vault.root, "linker"))?;
    assert!(
        linker.contains("[[docs/research/tooling/note]]"),
        "the inbound rewrite committed before the failure: {linker}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_category_get_set_roundtrip_moves_the_file() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("category-tool"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Category Note",
                "category": "standards"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let original_path = vault.docs_dir().join("research/standards/category-note.md");
    assert!(original_path.is_file());

    // get returns the category — via read(view=meta), the fold successor
    // of doc_category_get.
    let get = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "meta"}))),
        )
        .await?;
    assert!(!get.is_error.unwrap_or(false), "{}", first_text(&get));
    let get_json = get.structured_content.expect("structured content");
    assert_eq!(get_json["view"], "meta");
    assert_eq!(get_json["category"], "standards");
    assert_eq!(get_json["id"], id);

    // set moves the file and reports moved-from/moved-to — re-pointed
    // to the unified `edit` tool's `category_set` element op. The caller
    // passes the current version captured from the post-create read.
    let version = read_version(&client, &id).await?;
    let set = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "category_set", "category": "projects"}]),
        false,
    )
    .await?;
    assert!(!set.is_error.unwrap_or(false), "{}", first_text(&set));
    let set_result = set.structured_content.expect("structured content");
    let moved_report = &set_result["elements"][0];
    assert_eq!(moved_report["op"], "category_set");
    assert_eq!(moved_report["changed"], true);
    assert!(
        moved_report["from"]
            .as_str()
            .unwrap_or_default()
            .ends_with("research/standards/category-note.md"),
        "{set_result:?}"
    );
    assert!(
        moved_report["to"]
            .as_str()
            .unwrap_or_default()
            .ends_with("research/projects/category-note.md"),
        "{set_result:?}"
    );
    let moved_path = vault.docs_dir().join("research/projects/category-note.md");
    assert!(
        moved_path.is_file(),
        "file moved into the new category subdir"
    );
    assert!(!original_path.exists(), "old path gone");
    let text = fs::read_to_string(&moved_path)?;
    assert!(
        text.contains("category: \"projects\""),
        "frontmatter updated: {text}"
    );
    let next_version = set_result["version"].as_str().expect("version").to_string();

    // get works after the move; same-category set is a no-op.
    let get_after = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "meta"}))),
        )
        .await?;
    assert_eq!(
        get_after.structured_content.expect("structured content")["category"],
        "projects"
    );
    let noop = call_edit_elements(
        &client,
        &id,
        &next_version,
        json!([{"op": "category_set", "category": "projects"}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    assert_eq!(
        noop.structured_content.expect("structured content")["elements"][0]["changed"],
        false
    );

    // Unsafe categories and non-research-note docs error loudly.
    let current_version = read_version(&client, &id).await?;
    let bad = call_edit_elements(
        &client,
        &id,
        &current_version,
        json!([{"op": "category_set", "category": "../escape"}]),
        false,
    )
    .await?;
    assert!(bad.is_error.unwrap_or(false));
    assert!(
        first_text(&bad).contains("invalid category"),
        "{}",
        first_text(&bad)
    );
    let plain = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Plain"}))),
        )
        .await?;
    let plain_id = plain.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    // The merged meta view reports category ABSENCE on a non-research-note
    // instead of a loud error — a category is only meaningful for
    // research-notes, and the fold's metadata payload reports absence
    // rather than failing the whole metadata read.
    let wrong = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": plain_id, "view": "meta"}))),
        )
        .await?;
    assert!(!wrong.is_error.unwrap_or(false), "{}", first_text(&wrong));
    let wrong_json = wrong.structured_content.expect("structured content");
    assert_eq!(
        wrong_json["category"],
        serde_json::Value::Null,
        "category absent on non-research-notes: {wrong_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_create_rejects_unknown_type_and_missing_title() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("docs-errors"), "TEST")?).await;

    let unknown = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "bogus", "title": "X"}))),
        )
        .await?;
    assert!(unknown.is_error.unwrap_or(false), "unknown type must fail");
    assert!(first_text(&unknown).contains("unknown doc type"));

    let empty_title = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": ""}))),
        )
        .await?;
    assert!(
        empty_title.is_error.unwrap_or(false),
        "empty title must fail"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_create_supports_category_and_surfaces_warnings() -> anyhow::Result<()> {
    let root = temp_vault("doc-category");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A research-note with an explicit category lands in
    // docs/research/<category>/ and carries the category frontmatter.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Category Study",
                "category": "standards"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    assert!(
        created_json["path"]
            .as_str()
            .unwrap_or_default()
            .contains("/research/standards/category-study.md"),
        "{created_json:?}"
    );
    // The created doc conforms to its manifest (category supplied, all
    // required sections present from the template) — no warnings, so the
    // empty companions stay omitted (`conformance` is the structured
    // `warnings` trio).
    assert!(
        created_json.get("warnings").is_none() && created_json.get("warnings_count").is_none(),
        "{created_json:?}"
    );

    // A body override that drops required sections surfaces SECTIONS
    // warnings in the create result.
    let slim = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Slim",
                "body": "# Slim\n\n## Summary\n\ns\n"
            }))),
        )
        .await?;
    assert!(!slim.is_error.unwrap_or(false), "{}", first_text(&slim));
    let slim_json = slim.structured_content.expect("structured content");
    let findings = slim_json["warnings"].as_array().expect("warnings array");
    assert!(
        findings.iter().any(|finding| finding["rule"] == "SECTIONS"
            && finding["severity"] == "error"
            && finding["path"] == "docs/knowledge/slim.md"
            && finding["fix"] == "doctor_fix"),
        "{slim_json:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_create_category_param_with_body_override_succeeds() -> anyhow::Result<()> {
    // The `category` parameter satisfies the research-note
    // mandatory field on the body-override route (template resolution is
    // skipped there); the doc lands in the category subdir.
    let root = temp_vault("doc-category-body");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Body Override Study",
                "category": "tooling",
                "body": "# Body Override Study\n\n### Summary\n\ns\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    assert!(
        created_json["path"]
            .as_str()
            .unwrap_or_default()
            .contains("/research/tooling/body-override-study.md"),
        "{created_json:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_codeblock_add_edit_remove_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("codeblocks");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A doc whose body carries two fenced blocks (rust + mermaid).
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Codeblocks",
                "body": "# Codeblocks\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n```mermaid\ngraph LR\n    A --> B\n```\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut version = read_version(&client, &id).await?;

    // list reports both blocks with languages, content, line ranges, byte
    // offsets and the closed flag.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": id, "view": "codeblock"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let blocks = &listed.structured_content.expect("blocks")["items"];
    let arr = blocks.as_array().expect("blocks array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["index"], 1);
    assert_eq!(arr[0]["lang"], "rust");
    assert!(arr[0]["content"].as_str().unwrap().contains("fn main()"));
    assert!(arr[0]["start_line"].as_u64().unwrap() >= 1);
    assert!(arr[0]["end_line"].as_u64().unwrap() > arr[0]["start_line"].as_u64().unwrap());
    assert!(arr[0]["start_offset"].as_u64().unwrap() > 0);
    assert_eq!(arr[0]["closed"], true);
    assert_eq!(arr[1]["lang"], "mermaid");

    // add appends a python block via the folded `codeblock_add` element
    // op; the written file carries no derived keys
    // (content_hash/word_count are gone) and
    // `updated` is refreshed.
    let added = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "lang": "python", "content": "print(1)\n"}]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let add_json = added.structured_content.expect("add result");
    assert_eq!(
        add_json["elements"][0]["details"][0], "added code block 3 (lang: python)",
        "the porcelain phrase rides the element report"
    );
    assert_eq!(add_json["changed"], true);
    version = add_json["version"].as_str().expect("version").to_string();
    let file = fs::read_to_string(doc_path(&root, "codeblocks"))?;
    assert!(file.contains("```python\nprint(1)\n```"), "{file}");
    assert!(!file.contains("content_hash"), "{file}");
    assert!(!file.contains("word_count"), "{file}");
    let doc = Document::parse(&file)?;
    assert!(
        doc.frontmatter
            .as_ref()
            .and_then(|fm| fm.get(serde_yaml::Value::String("updated".to_string())))
            .and_then(serde_yaml::Value::as_str)
            .is_some_and(|u| !u.is_empty()),
        "updated must be refreshed after add"
    );

    // The add op REQUIRES the language at its
    // single site — the folded op constructor: omitting it is a loud
    // rejection naming MD040 and the curated list.
    let no_lang = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "content": "fn main() {}\n"}]),
        false,
    )
    .await?;
    assert!(no_lang.is_error.unwrap_or(false), "lang is required");
    let no_lang_msg = first_text(&no_lang);
    assert!(
        no_lang_msg.contains("MD040") && no_lang_msg.contains("makefile"),
        "missing lang must be rejected at the single site: {no_lang_msg}"
    );

    // edit 1 --lang text changes only the language (content byte-identical).
    let edited = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_edit", "index": 1, "lang": "text"}]),
        false,
    )
    .await?;
    assert!(!edited.is_error.unwrap_or(false), "{}", first_text(&edited));
    version = edited.structured_content.expect("edit")["version"]
        .as_str()
        .expect("version")
        .to_string();
    let file = fs::read_to_string(doc_path(&root, "codeblocks"))?;
    assert!(
        file.contains("```text\nfn main() {\n    println!(\"hi\");\n}\n```"),
        "{file}"
    );

    // Re-applying the same edit is a no-op (changed = false), still
    // succeeding — parity with the dedicated tool it folded.
    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_edit", "index": 1, "lang": "text"}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    assert_eq!(noop.structured_content.expect("noop")["changed"], false);
    version = read_version(&client, &id).await?;

    // remove 2 drops the mermaid block.
    let removed = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_remove", "index": 2}]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    assert_eq!(
        removed.structured_content.expect("removed")["changed"],
        true
    );
    let file = fs::read_to_string(doc_path(&root, "codeblocks"))?;
    assert!(!file.contains("mermaid"), "{file}");
    version = read_version(&client, &id).await?;

    // Errors: invalid language (with the valid list), out-of-range index
    // (with the count), and a closing-fence content line (with the line).
    let bad_lang = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "lang": "cobol", "content": "x"}]),
        false,
    )
    .await?;
    assert!(bad_lang.is_error.unwrap_or(false), "cobol must fail");
    let err = first_text(&bad_lang);
    assert!(err.contains("invalid language"), "{err}");
    assert!(err.contains("makefile"), "valid list: {err}");

    let oob = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_remove", "index": 9}]),
        false,
    )
    .await?;
    assert!(oob.is_error.unwrap_or(false), "index 9 of 2 must fail");
    assert!(first_text(&oob).contains("have 2"), "{}", first_text(&oob));

    let fence = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "lang": "python", "content": "a\n```\nb"}]),
        false,
    )
    .await?;
    assert!(fence.is_error.unwrap_or(false), "closing fence must fail");
    assert!(
        first_text(&fence).contains("line 2"),
        "{}",
        first_text(&fence)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `codeblock_add` accepts a section `path` and lands the
/// block at the end of that section (not the document end), clamped
/// against the managed tail.
#[tokio::test]
async fn edit_tool_codeblock_add_with_path_targets_the_section() -> anyhow::Result<()> {
    let root = temp_vault("codeblock-path");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Section blocks",
                "body": "# Section blocks\n\nIntro.\n\n## Alpha\n\nalpha text\n\n## Beta\n\nbeta text\n",
            }))),
        )
        .await?;
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let version = mcp_doc_version(&client, &id).await;

    let added = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "lang": "rust", "content": "fn main() {}\n", "path": ["Alpha"]}]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let add_json = added.structured_content.expect("add result");
    assert_eq!(
        add_json["elements"][0]["details"][0],
        "added code block 1 (lang: rust, into section [\"Alpha\"])",
        "the porcelain phrase names the section"
    );
    let file = std::fs::read_to_string(doc_path(&root, "section-blocks"))?;
    assert!(
        file.contains("## Alpha\n\nalpha text\n\n```rust\nfn main() {}\n```\n\n## Beta"),
        "the block lands at the end of Alpha, before Beta:\n{file}"
    );

    // `index` + `path` together reject loudly.
    let version = mcp_doc_version(&client, &id).await;
    let conflict = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "lang": "rust", "content": "x\n", "index": 1, "path": ["Alpha"]}]),
        false,
    )
    .await?;
    assert!(
        conflict.is_error.unwrap_or(false),
        "index+path must reject: {}",
        first_text(&conflict)
    );
    assert!(
        first_text(&conflict).contains("cannot combine"),
        "the conflict is named: {}",
        first_text(&conflict)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_tool_codeblock_add_variant_carries_the_md040_contract() -> anyhow::Result<()> {
    // The `codeblock_add` element op's wire shape must name the
    // fence-language rule — the `lang` property description names MD040
    // and marks the requirement the op constructor enforces at its
    // single site.
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("codeblock-add-desc"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let tool = tools
        .iter()
        .find(|tool| tool.name == "edit")
        .expect("edit tool");
    let schema = serde_json::to_value(&tool.input_schema).expect("edit input schema");
    let variant = find_op_variant(&schema, "codeblock_add").expect("codeblock_add variant");
    let lang_desc = variant["properties"]["lang"]["description"]
        .as_str()
        .expect("lang description");
    assert!(
        lang_desc.contains("MD040"),
        "lang description must name the MD040 fence-language rule: {lang_desc}"
    );
    assert!(
        lang_desc.contains("REQUIRED"),
        "lang description must mark the requirement (the constructor enforces it): {lang_desc}"
    );
    assert!(
        !lang_desc.contains("defaults to text") && !lang_desc.contains("when omitted"),
        "lang description must not advertise a language default: {lang_desc}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// Find the oneOf member of `schema` whose `op` const discriminator is
/// `tag` (the serde-tag convention — same walk the surface-eval
/// harness runs).
fn find_op_variant<'a>(value: &'a serde_json::Value, tag: &str) -> Option<&'a serde_json::Value> {
    if let Some(constant) = value
        .get("properties")
        .and_then(|p| p.get("op"))
        .and_then(|op| op.get("const"))
        && constant.as_str() == Some(tag)
    {
        return Some(value);
    }
    for key in ["oneOf", "anyOf", "allOf", "items", "$defs"] {
        if let Some(child) = value.get(key) {
            if let Some(found) = child
                .as_array()
                .and_then(|items| items.iter().find_map(|item| find_op_variant(item, tag)))
            {
                return Some(found);
            }
            if let Some(found) = child
                .as_object()
                .and_then(|map| map.values().find_map(|item| find_op_variant(item, tag)))
            {
                return Some(found);
            }
        }
    }
    None
}

#[tokio::test]
async fn elements_details_add_edit_remove_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("details");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A doc whose body carries two details blocks (one with a summary,
    // one without).
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Details",
                "body": "# Details\n\n<details>\n<summary>What is X?</summary>\n\nThe answer.\n</details>\n\n<details>\nNo summary here.\n</details>\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // list reports both blocks with summaries, content, line ranges,
    // byte offsets and the closed flag.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": id, "view": "details"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let listed_json = listed.structured_content.expect("details").clone();
    let details = &listed_json["items"];
    let arr = details.as_array().expect("details array");
    // Three blocks: the two user blocks plus the tool-managed History
    // tail folded as a protected block (the canonical form).
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["index"], 1);
    assert_eq!(arr[0]["summary"], "What is X?");
    assert_eq!(arr[0]["has_summary"], true);
    assert_eq!(arr[0]["summary_closed"], true);
    assert!(arr[0]["content"].as_str().unwrap().contains("The answer."));
    assert!(arr[0]["start_line"].as_u64().unwrap() >= 1);
    assert!(arr[0]["end_line"].as_u64().unwrap() > arr[0]["start_line"].as_u64().unwrap());
    assert_eq!(arr[0]["closed"], true);
    assert_eq!(arr[1]["summary"], "");
    assert_eq!(arr[1]["has_summary"], false);
    // The folded managed tail block carries the canonical marker
    // summary and the section heading inside its content.
    assert_eq!(arr[2]["index"], 3);
    assert_eq!(arr[2]["has_summary"], true);
    assert_eq!(arr[2]["summary_closed"], true);
    assert!(
        arr[2]["summary"].as_str().unwrap().contains("History ("),
        "{arr:?}"
    );
    assert!(
        arr[2]["summary"]
            .as_str()
            .unwrap()
            .contains("auto-generated; use nask history tools"),
        "{arr:?}"
    );
    assert_eq!(arr[2]["closed"], true);
    assert!(
        arr[2]["content"].as_str().unwrap().contains("## History"),
        "{arr:?}"
    );
    // Empty extra envelope fields are omitted (skip-when-empty).
    assert!(listed_json.get("stray_closes").is_none());

    // add inserts a third user block before the folded tail via the
    // `details_add` element op; the written file carries no derived
    // keys (content_hash/word_count are gone).
    let mut version = read_version(&client, &id).await?;
    let added = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_add", "summary": "Why?", "content": "Because.\n"}]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let add_json = added.structured_content.expect("add result");
    assert_eq!(
        add_json["elements"][0]["details"][0], "added details block 3 (\"Why?\")",
        "the porcelain phrase rides the element report"
    );
    assert_eq!(add_json["changed"], true);
    version = add_json["version"].as_str().expect("version").to_string();
    let file = fs::read_to_string(doc_path(&root, "details"))?;
    assert!(
        file.contains("<details>\n<summary>Why?</summary>\n\nBecause.\n</details>"),
        "{file}"
    );
    assert!(!file.contains("content_hash"), "{file}");
    assert!(!file.contains("word_count"), "{file}");

    // edit 1 changes the summary only (content byte-identical).
    let edited = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_edit", "index": 1, "summary": "Renamed?"}]),
        false,
    )
    .await?;
    assert!(!edited.is_error.unwrap_or(false), "{}", first_text(&edited));
    version = edited.structured_content.expect("edit")["version"]
        .as_str()
        .expect("version")
        .to_string();
    let file = fs::read_to_string(doc_path(&root, "details"))?;
    assert!(file.contains("<summary>Renamed?</summary>"), "{file}");
    assert!(file.contains("The answer."), "{file}");

    // Re-applying the same summary is a no-op (changed = false), still
    // succeeding — parity with the dedicated tool it folded.
    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_edit", "index": 1, "summary": "Renamed?"}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    assert_eq!(noop.structured_content.expect("noop")["changed"], false);

    // edit 3 with an empty summary removes the block's summary (the
    // convention lint warns on that state — the op allows it).
    let removed_summary = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_edit", "index": 3, "summary": ""}]),
        false,
    )
    .await?;
    assert!(
        !removed_summary.is_error.unwrap_or(false),
        "{}",
        first_text(&removed_summary)
    );
    version = removed_summary.structured_content.expect("removed")["version"]
        .as_str()
        .expect("version")
        .to_string();
    let file = fs::read_to_string(doc_path(&root, "details"))?;
    assert!(!file.contains("<summary>Why?</summary>"), "{file}");

    // remove 2 drops the summary-less block.
    let removed = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_remove", "index": 2}]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    let removed_json = removed.structured_content.clone().expect("removed");
    version = removed_json["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_eq!(removed_json["changed"], true);
    let file = fs::read_to_string(doc_path(&root, "details"))?;
    assert!(!file.contains("No summary here."), "{file}");

    // Errors: empty summary on add, out-of-range index (with the
    // count), and a content line that would close the block (with the
    // content line number).
    let empty = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_add", "summary": "  ", "content": "x"}]),
        false,
    )
    .await?;
    assert!(empty.is_error.unwrap_or(false), "empty summary must fail");
    assert!(
        first_text(&empty).contains("summary must not be empty"),
        "{}",
        first_text(&empty)
    );

    let oob = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_remove", "index": 9}]),
        false,
    )
    .await?;
    assert!(oob.is_error.unwrap_or(false), "index 9 of 3 must fail");
    assert!(first_text(&oob).contains("have 3"), "{}", first_text(&oob));

    let closing = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_add", "summary": "S", "content": "a\n</details>\nb"}]),
        false,
    )
    .await?;
    assert!(closing.is_error.unwrap_or(false), "closing tag must fail");
    assert!(
        first_text(&closing).contains("line 2"),
        "{}",
        first_text(&closing)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_serves_the_seven_views_across_entities() -> anyhow::Result<()> {
    let root = temp_vault("elements-views");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A doc with a codeblock, a details block, links + wikilinks in a
    // section, and a related entry; plus an issue with a subtasks
    // checklist (the unified elements tool).
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Elements",
                "body": "# Elements\n\n## Code\n\n```rust\nfn main() {}\n```\n\n## Fold\n\n<details>\n<summary>Gate</summary>\nAll green.\n</details>\n\n## Refs\n\n[spec](https://example.com/spec)\n\n[[TEST-iss001|tracked]]\n\n## Related\n\n- [tracked by](https://example.com/t)\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // codeblock listing (doc side): items tagged `element: codeblock`.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "codeblock"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    assert_eq!(json["id"], doc_id.as_str());
    assert_eq!(json["target"], "doc");
    assert_eq!(json["view"], "codeblock");
    assert!(
        json["version"]
            .as_str()
            .unwrap_or_default()
            .starts_with("sha256:")
    );
    let items = json["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["element"], "codeblock");
    assert_eq!(items[0]["lang"], "rust");
    assert_eq!(items[0]["closed"], true);

    // details listing carries stray_closes at the envelope.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "details"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    // Empty extra envelope fields are OMITTED (skip-when-empty), so a
    // details listing without strays carries no stray_closes key.
    assert!(
        json.get("stray_closes")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)),
        "stray_closes omitted when empty: {json:?}"
    );
    assert_eq!(json["items"][0]["element"], "details");
    assert_eq!(json["items"][0]["summary"], "Gate");

    // link listing is section-scoped (root-anchored heading path).
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "link", "section": ["Elements", "Refs"]
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    let items = json["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["element"], "link");
    assert_eq!(items[0]["label"], "spec");
    assert_eq!(items[0]["uri"], "https://example.com/spec");

    // wikilink listing (same section scope).
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "wikilink", "section": ["Elements", "Refs"]
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    let items = json["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["element"], "wikilink");
    assert_eq!(items[0]["target"], "TEST-iss001");
    assert_eq!(items[0]["alias"], "tracked");

    // the `map` catalogue on the doc lists the doc-legal views with
    // their section scoping.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "map"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    assert_eq!(json["view"], "map");
    let supported: Vec<&str> = json["supported"]
        .as_array()
        .expect("supported")
        .iter()
        .map(|entry| entry["view"].as_str().expect("view tag"))
        .collect();
    assert_eq!(
        supported,
        ["codeblock", "details", "link", "wikilink", "related"],
        "{json:?}"
    );

    // The retired `comment` view rejects loudly naming the comments tool
    // (a schema-level rejection, never an empty-listing door).
    let retired = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "comment"
            }))),
        )
        .await;
    let message = match retired {
        Err(error) => error.to_string(),
        Ok(result) => {
            assert!(
                result.is_error.unwrap_or(false),
                "the retired comment view must reject: {}",
                first_text(&result)
            );
            first_text(&result)
        }
    };
    assert!(message.contains("comments"), "{message}");

    // related listing on the doc.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "related"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    let items = json["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["element"], "related");
    assert_eq!(items[0]["kind"], "link");
    assert_eq!(items[0]["target"], "https://example.com/t");

    // Issue side: subtask + related on a live issue.
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Element host",
                "body": "Body.\n\n## Subtasks\n\n- [x] one\n- [ ] two\n"
            }))),
        )
        .await?;
    assert!(!issue.is_error.unwrap_or(false), "{}", first_text(&issue));
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": issue_id, "view": "subtask"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    assert_eq!(json["target"], "issue");
    let items = json["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["element"], "subtask");
    assert_eq!(items[0]["done"], true);
    assert_eq!(items[0]["text"], "one");
    assert_eq!(items[1]["done"], false);
    assert_eq!(items[1]["text"], "two");

    // related on the issue (empty but valid).
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": issue_id, "view": "related"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    assert_eq!(
        listed.structured_content.expect("related")["items"]
            .as_array()
            .expect("items")
            .len(),
        0
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_reports_code_span_labels_unmasked() -> anyhow::Result<()> {
    let root = temp_vault("list-elements-code-span");
    let vault = Vault::init(&root, "TEST")?;
    // A doc whose link and related-entry labels are code spans holding
    // the target path.
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "labels"),
        "---\nid: TEST-lab001\ntype: doc\ntitle: Labels\ncreated: now\nupdated: now\n---\n\n# Labels\n\n## Refs\n\n[`docs/a.md`](docs/a.md)\n\n## Related\n\n- [`docs/b.md`](docs/b.md)\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-lab001", "view": "link", "section": ["Labels", "Refs"]
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    assert_eq!(json["items"][0]["label"], "`docs/a.md`", "{json:?}");
    assert_eq!(json["items"][0]["uri"], "docs/a.md");

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-lab001", "view": "related"
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    assert_eq!(json["items"][0]["label"], "`docs/b.md`", "{json:?}");
    assert_eq!(json["items"][0]["target"], "docs/b.md");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_reports_wikilink_code_span_aliases_unmasked() -> anyhow::Result<()> {
    let root = temp_vault("list-elements-wikilink-alias");
    let vault = Vault::init(&root, "TEST")?;
    // A doc whose wikilink alias is a code span — the listing must report
    // the alias, not a masked blank.
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "wiki-alias"),
        "---\nid: TEST-wik001\ntype: doc\ntitle: Wiki Alias\ncreated: now\nupdated: now\n---\n\n# Wiki Alias\n\n## Refs\n\n[[TEST-iss001|`tracked`]]\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-wik001", "view": "wikilink", "section": ["Wiki Alias", "Refs"]
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("structured content");
    assert_eq!(json["items"][0]["element"], "wikilink", "{json:?}");
    assert_eq!(json["items"][0]["target"], "TEST-iss001");
    assert_eq!(json["items"][0]["alias"], "`tracked`");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_rejects_unsupported_combos_loudly() -> anyhow::Result<()> {
    let root = temp_vault("list-elements-reject");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Plain",
                "body": "# Plain\n\ntext\n"
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "No blocks"
            }))),
        )
        .await?;
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Doc-only elements at an issue target reject loudly, naming both
    // entities (the edit seam's supports() convention).
    for element in ["codeblock", "details", "link", "wikilink"] {
        let rejected = client
            .call_tool(
                CallToolRequestParams::new("elements").with_arguments(args(&json!({
                    "target": issue_id, "view": element
                }))),
            )
            .await?;
        assert!(
            rejected.is_error.unwrap_or(false),
            "{element} x issue must reject"
        );
        let message = first_text(&rejected);
        assert!(message.contains(element), "{message}");
        assert!(message.contains("issue"), "{message}");
    }

    // The issue-only subtask element at a doc target rejects loudly.
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "subtask"
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "subtask x doc must reject"
    );
    let message = first_text(&rejected);
    assert!(
        message.contains("subtask") && message.contains("issue"),
        "{message}"
    );

    // A non-empty section on a whole-entity element rejects loudly.
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "codeblock", "section": ["Plain"]
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "section x codeblock must reject"
    );
    assert!(
        first_text(&rejected).contains("section"),
        "{}",
        first_text(&rejected)
    );

    // Plain Markdown is never an element-listing target.
    fs::write(doc_path(&root, "plain-note"), "# Plain\n\nbody\n")?;
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "docs/plain-note.md", "view": "codeblock"
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "plain markdown must reject"
    );
    assert!(
        first_text(&rejected)
            .to_lowercase()
            .contains("plain markdown"),
        "{}",
        first_text(&rejected)
    );

    // Unknown element values are schema-rejected by rmcp (enum), never
    // silently empty-listed.
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": doc_id, "view": "frontmatter"
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "frontmatter is NOT an element kind: {}",
        first_text(&rejected)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_window_defaults_capped_and_limit_zero_rejects() -> anyhow::Result<()> {
    let root = temp_vault("elements-window");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    let mut links = String::new();
    for i in 1..=25 {
        let _ = writeln!(links, "[{i}](https://example.com/{i})");
    }
    fs::write(
        doc_path(&vault.root, "window"),
        format!(
            "---\nid: TEST-win001\ntype: doc\ntitle: Window\ncreated: now\nupdated: now\n---\n\n# Window\n\n## Refs\n\n{links}"
        ),
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    // The default window is capped (20) and reports the pre-window total.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-win001", "view": "link", "section": ["Window", "Refs"]
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let json = listed.structured_content.expect("listing");
    assert_eq!(
        json["items"].as_array().expect("items").len(),
        20,
        "the default window is capped: {json:?}"
    );
    assert_eq!(json["total"], 25, "{json:?}");
    assert_eq!(json["limit"], 20, "{json:?}");

    // limit: 0 rejects loudly (the shared paginate seam).
    let zero = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-win001", "view": "link", "section": ["Window", "Refs"], "limit": 0
            }))),
        )
        .await?;
    assert!(zero.is_error.unwrap_or(false), "limit 0 must reject");
    assert!(
        first_text(&zero).contains("limit must be >= 1"),
        "{}",
        first_text(&zero)
    );

    // offset pages through: items 21..25.
    let page = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-win001", "view": "link", "section": ["Window", "Refs"], "offset": 20
            }))),
        )
        .await?;
    let json = page.structured_content.expect("page");
    assert_eq!(
        json["items"].as_array().expect("items").len(),
        5,
        "{json:?}"
    );
    assert_eq!(json["offset"], 20, "{json:?}");
    assert_eq!(json["total"], 25, "{json:?}");

    // The windowless `map` catalogue: limit: 0 rejects loudly there too
    // (the shared seam validates the window before the view dispatch),
    // while a positive window has no effect on it.
    let map_plain = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-win001", "view": "map"
            }))),
        )
        .await?;
    assert!(
        !map_plain.is_error.unwrap_or(false),
        "{}",
        first_text(&map_plain)
    );
    let map_payload = map_plain.structured_content.expect("map");
    assert_eq!(map_payload["view"], "map", "{map_payload:?}");

    let map_zero = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-win001", "view": "map", "limit": 0
            }))),
        )
        .await?;
    assert!(
        map_zero.is_error.unwrap_or(false),
        "map limit 0 must reject"
    );
    assert!(
        first_text(&map_zero).contains("limit must be >= 1"),
        "{}",
        first_text(&map_zero)
    );

    let map_windowed = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({
                "target": "TEST-win001", "view": "map", "limit": 3, "offset": 2
            }))),
        )
        .await?;
    assert!(
        !map_windowed.is_error.unwrap_or(false),
        "{}",
        first_text(&map_windowed)
    );
    assert_eq!(
        map_windowed.structured_content.expect("map windowed"),
        map_payload,
        "a positive window has no effect on the catalogue"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_toc_computes_entries_and_block() -> anyhow::Result<()> {
    let root = temp_vault("toc");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Toccy",
                "body": "# Toccy\n\n## Alpha\n\na\n\n### Sub\n\ns\n\n## Beta\n\nb\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let result = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "toc"}))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let toc = result.structured_content.expect("toc");
    assert_eq!(toc["view"], "toc", "{toc}");
    let entries = toc["entries"].as_array().expect("entries");
    // Alpha + Sub + Beta (the auto ## History lands last).
    assert_eq!(entries.len(), 4, "{toc}");
    assert_eq!(entries[0]["title"], "Alpha");
    assert_eq!(entries[0]["anchor"], "alpha");
    assert_eq!(entries[0]["level"], 2);
    assert_eq!(entries[1]["title"], "Sub");
    assert_eq!(entries[1]["anchor"], "sub");
    assert_eq!(entries[1]["level"], 3);
    assert_eq!(entries[2]["title"], "Beta");
    assert_eq!(toc["present"], false, "{toc}");
    let block = toc["block"].as_str().expect("block");
    assert!(block.contains("## Table of Contents"), "{block}");
    assert!(block.contains("- [Alpha](#alpha)"), "{block}");
    assert!(block.contains("  - [Sub](#sub)"), "{block}");

    // Read-only: the doc on disk is untouched.
    let file = fs::read_to_string(doc_path(&root, "toccy"))?;
    assert!(!file.contains("Table of Contents"), "{file}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_line_ops_roundtrip_with_loud_errors() -> anyhow::Result<()> {
    // The line trio is reachable through the unified
    // `edit` tool as delegated element ops; the retired tools' insert /
    // replace / remove semantics carry over (tolerant cascade, no-op
    // detection, loud per-op failures).
    let root = temp_vault("line");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Lined",
                "body": "# Lined\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nfirst\n\nsecond\n\n## Related\n\nrel\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let doc_path = doc_path(&root, "lined");

    let read = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))))
        .await?;
    let mut version = read.structured_content.expect("read")["version"]
        .as_str()
        .expect("version")
        .to_string();

    let missing_version = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "operations": [{"op": "line_remove", "anchor": "first"}]
            }))),
        )
        .await?;
    assert!(
        missing_version.is_error.unwrap_or(false),
        "missing version must fail"
    );

    // insert after the anchor line.
    let inserted = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_insert", "anchor": "first", "content": "mid"}]),
        false,
    )
    .await?;
    assert!(
        !inserted.is_error.unwrap_or(false),
        "{}",
        first_text(&inserted)
    );
    let ins = inserted.structured_content.expect("insert");
    assert_eq!(ins["changed"], true);
    assert!(
        ins.get("operation_count").is_none(),
        "line edits carry per-op verdicts, so operation_count is omitted: {ins}"
    );
    assert!(
        ins["ops"].as_array().is_some_and(|ops| !ops.is_empty()),
        "line edits carry per-op verdicts: {ins}"
    );
    version = ins["version"].as_str().expect("new version").to_string();
    let file = fs::read_to_string(&doc_path)?;
    assert!(file.contains("first\nmid"), "{file}");

    // insert before via line number.
    let line_no = file.lines().position(|l| l == "second").unwrap() + 1;
    let inserted = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_insert", "line": line_no, "content": "lead", "before": true}]),
        false,
    )
    .await?;
    assert!(
        !inserted.is_error.unwrap_or(false),
        "{}",
        first_text(&inserted)
    );
    version = inserted.structured_content.as_ref().expect("insert")["version"]
        .as_str()
        .expect("new version")
        .to_string();
    let file = fs::read_to_string(&doc_path)?;
    assert!(file.contains("lead\nsecond"), "{file}");

    // replace the anchor line.
    let replaced = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "anchor": "mid", "content": "middle"}]),
        false,
    )
    .await?;
    assert!(
        !replaced.is_error.unwrap_or(false),
        "{}",
        first_text(&replaced)
    );
    version = replaced.structured_content.as_ref().expect("replace")["version"]
        .as_str()
        .expect("new version")
        .to_string();
    let file = fs::read_to_string(&doc_path)?;
    assert!(file.contains("first\nmiddle"), "{file}");

    // Replacing a line with its own content is a no-op (changed = false,
    // nothing written).
    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "anchor": "middle", "content": "middle"}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    let noop_content = noop.structured_content.expect("noop");
    assert_eq!(noop_content["changed"], false);
    version = noop_content["version"]
        .as_str()
        .expect("new version")
        .to_string();

    // remove the anchor line.
    let removed = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_remove", "anchor": "middle"}]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    let removed_content = removed.structured_content.expect("remove");
    assert_eq!(removed_content["changed"], true);
    version = removed_content["version"]
        .as_str()
        .expect("new version")
        .to_string();
    let file = fs::read_to_string(&doc_path)?;
    assert!(!file.contains("middle"), "{file}");

    // Ambiguity is a loud per-op verdict: the reason names the anchor
    // and the suggestion carries the scored candidates plus the
    // recovery action (the structured `{operation, candidates,
    // next_action}` JSON stays a CLI `--json` payload).
    let ambiguous = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_remove", "anchor": "n"}]),
        false,
    )
    .await?;
    assert!(ambiguous.is_error.unwrap_or(false), "must fail");
    let verdict: serde_json::Value =
        serde_json::from_str(&first_text(&ambiguous)).expect("structured rejection JSON");
    assert_eq!(verdict["applied"], false);
    let reason = verdict["ops"][0]["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("ambiguous anchor"), "{verdict}");
    assert!(
        reason.contains("second"),
        "the reason lists the scored candidates: {reason}"
    );
    let suggestion = verdict["ops"][0]["suggestion"].as_str().unwrap_or_default();
    assert!(
        suggestion.contains("--line") || suggestion.contains("line number"),
        "the recovery action is present: {suggestion}"
    );

    // Not-found and missing-target are loud too.
    let ghost = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_remove", "anchor": "zzz"}]),
        false,
    )
    .await?;
    assert!(ghost.is_error.unwrap_or(false), "must fail");
    let ghost_reason = serde_json::from_str::<serde_json::Value>(&first_text(&ghost))
        .expect("structured rejection JSON")["ops"][0]["reason"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(ghost_reason.contains("matches no line"), "{ghost_reason}");
    let neither = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_remove"}]),
        false,
    )
    .await?;
    assert!(neither.is_error.unwrap_or(false), "must fail");
    let neither_shape: serde_json::Value =
        serde_json::from_str(&first_text(&neither)).expect("structured rejection JSON");
    assert!(
        neither_shape["ops"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("neither an anchor nor a line number"),
        "{}",
        first_text(&neither)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Consumer wiring: on an anchor miss the `edit` line ops
/// fail with a per-op verdict whose suggestion half carries the scored
/// candidate lines and the recovery action. Suggestions are advisory
/// only — nothing fuzzy is applied, and a stale version still takes
/// precedence over any suggestion work.
#[tokio::test]
async fn edit_line_op_anchor_failure_carries_scored_candidates() -> anyhow::Result<()> {
    let root = temp_vault("line-suggestions");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let id = create_doc_via_mcp(
        &client,
        "doc",
        "Notes",
        "# Notes\n\n## Summary\n\nalpha one\n\nbravo line\n\nalpha two\n",
    )
    .await?;
    let version = read_version(&client, &id).await?;

    // Not-found: the verdict reason names the anchor; the suggestion
    // leads with the closest scored line (the typo'd target).
    let ghost = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_remove", "anchor": "brvo line"}]),
        false,
    )
    .await?;
    assert!(ghost.is_error.unwrap_or(false), "typo'd anchor must fail");
    let verdict: serde_json::Value =
        serde_json::from_str(&first_text(&ghost)).expect("structured rejection JSON");
    let suggestion = verdict["ops"][0]["suggestion"].as_str().unwrap_or_default();
    assert!(
        suggestion.contains("bravo line"),
        "the near-miss candidate is suggested: {suggestion}"
    );
    assert!(
        suggestion.contains("--line") || suggestion.contains("line number"),
        "the recovery action is present: {suggestion}"
    );
    // Nothing was written.
    let file = fs::read_to_string(doc_path(&root, "notes"))?;
    assert!(file.contains("bravo line"), "{file}");

    // Ambiguity: the reason lists BOTH matches as numbered candidates.
    let ambiguous = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "anchor": "alpha", "content": "x"}]),
        false,
    )
    .await?;
    assert!(ambiguous.is_error.unwrap_or(false), "ambiguity must fail");
    let verdict: serde_json::Value =
        serde_json::from_str(&first_text(&ambiguous)).expect("structured rejection JSON");
    let reason = verdict["ops"][0]["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("alpha one") && reason.contains("alpha two"),
        "{reason}"
    );
    assert!(reason.contains("2 lines"), "{reason}");
    let file = fs::read_to_string(doc_path(&root, "notes"))?;
    assert!(
        file.contains("alpha one") && file.contains("alpha two"),
        "{file}"
    );

    // Stale-version precedence: a stale token is
    // diagnosed per op before anchor resolution.
    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "line_remove", "anchor": "brvo line"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale token must fail");
    let message = first_text(&stale);
    assert!(message.contains("stale"), "{message}");
    assert!(
        !message.contains("matches no line"),
        "anchor resolution must not run behind a stale version: {message}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Consumer wiring: the `edit` line ops resolve anchors
/// through the tolerant cascade and surface the match class and the
/// verification hint in the result JSON — the same classifications the
/// CLI exposes. (The `verify` findings stay structurally
/// empty for doc targets: the canonical write gate requires a
/// lint-clean result, so no finding can survive a successful write —
/// the retired plain-markdown surface where findings rode along was
/// entity-scoped away with the fold.)
#[tokio::test]
async fn edit_line_op_tolerant_replace_surfaces_match_class_and_verify() -> anyhow::Result<()> {
    let root = temp_vault("line-tolerant");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let id = create_doc_via_mcp(
        &client,
        "doc",
        "Drift",
        "# Drift\n\n## Summary\n\nintro  line   with   spacing\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
    )
    .await?;
    let version = read_version(&client, &id).await?;

    // The anchor is the whitespace-normalized form of the stored line.
    let replaced = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "anchor": "intro line with spacing", "content": "intro fixed"}]),
        false,
    )
    .await?;
    assert!(
        !replaced.is_error.unwrap_or(false),
        "tolerant replace must apply: {}",
        first_text(&replaced)
    );
    let content = replaced.structured_content.expect("replace");
    assert_eq!(content["match_kind"], "whitespace");
    assert!(
        content["verify_hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("verify the edit")),
        "verify hint surfaced: {content}"
    );
    assert_eq!(content["changed"], true);
    let file = fs::read_to_string(doc_path(&root, "drift"))?;
    assert!(file.contains("intro fixed"), "{file}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_line_op_exact_match_carries_no_confidence_fields() -> anyhow::Result<()> {
    let root = temp_vault("line-exact-flags");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let id = create_doc_via_mcp(
        &client,
        "doc",
        "Exact Line",
        "# Exact Line\n\n## Summary\n\nbody\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
    )
    .await?;
    let version = read_version(&client, &id).await?;

    let replaced = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "line_replace", "anchor": "body", "content": "replaced"}]),
        false,
    )
    .await?;
    assert!(
        !replaced.is_error.unwrap_or(false),
        "{}",
        first_text(&replaced)
    );
    let content = replaced.structured_content.expect("replace");
    assert!(
        content.get("match_kind").is_none(),
        "exact is the default match class and is omitted: {content}"
    );
    assert!(content.get("similarity").is_none(), "{content}");
    assert!(content.get("verify_hint").is_none(), "{content}");
    assert!(
        content.get("verify").is_none(),
        "exact apply serializes no findings (skip-if-empty): {content}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_line_op_stale_version_precedes_missing_anchor_error() -> anyhow::Result<()> {
    let root = temp_vault("line-stale-anchor");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Lined",
                "body": "# Lined\n\n## Summary\n\nsum\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id
            }))),
        )
        .await?;
    let old_version = read.structured_content.expect("read")["version"]
        .as_str()
        .expect("version")
        .to_string();

    let path = doc_path(&root, "lined");
    let current_text = fs::read_to_string(&path)?.replace("sum", "changed externally");
    fs::write(&path, &current_text)?;
    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id
            }))),
        )
        .await?;
    let current_version = read.structured_content.expect("read")["version"]
        .as_str()
        .expect("version")
        .to_string();

    let result = call_edit_elements(
        &client,
        &id,
        &old_version,
        json!([{"op": "line_replace", "anchor": "sum", "content": "replacement"}]),
        false,
    )
    .await?;
    assert!(result.is_error.unwrap_or(false), "must reject stale edit");
    let message = first_text(&result);
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains(&current_version), "{message}");
    assert!(message.contains("re-read"), "{message}");
    assert!(!message.contains("matches no line"), "{message}");
    assert!(fs::read_to_string(&path)?.contains("changed externally"));
    assert!(!fs::read_to_string(&path)?.contains("replacement"));

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_comment_add_list_roundtrip_with_reply() -> anyhow::Result<()> {
    // The comment mutation routes through the `comments` tool's `add`
    // op (the one door for comment content).
    let root = temp_vault_with_actor("comments", "mcp-commenter");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Commented",
                "body": "# Commented\n\n## Details\n\nstuff\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // Deterministic author for the comment (the chain's NASK_ACTOR
    // stage; the same pattern as issue_subtask_set's test).

    // Comment mutators travel through the `comments` tool (the one door
    // for comment content). Capture the token after create and pass it
    // on every comment add.
    let mut version = read_version(&client, &id).await?;
    let added = call_comments(
        &client,
        json!({"target": &id, "op": "add", "body": "First question", "expect_version": version}),
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let added_json = added.structured_content.expect("structured content");
    assert_eq!(added_json["comment"]["id"], "c1", "{added_json}");
    assert_eq!(
        added_json["comment"]["body"], "First question",
        "{added_json}"
    );
    assert_eq!(
        added_json["comment"]["author"], "mcp-commenter",
        "{added_json}"
    );
    version = added_json["version"].as_str().expect("version").to_string();

    let replied = call_comments(
        &client,
        json!({
            "target": &id,
            "op": "add",
            "body": "Good answer",
            "reply_to": "c1",
            "expect_version": version,
        }),
    )
    .await?;
    assert!(
        !replied.is_error.unwrap_or(false),
        "{}",
        first_text(&replied)
    );
    let replied_json = replied.structured_content.expect("structured content");
    assert_eq!(replied_json["comment"]["id"], "c1-r1", "{replied_json}");
    version = replied_json["version"]
        .as_str()
        .expect("version")
        .to_string();

    let listed = client
        .call_tool(
            CallToolRequestParams::new("comments")
                .with_arguments(args(&json!({"target": id, "op": "list"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let list_json = listed.structured_content.expect("structured content");
    let comments = list_json["comments"].as_array().expect("comments array");
    // The index is flat and index-only: one entry per comment (replies
    // carry their parent link), bodies excluded.
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0]["id"], "c1");
    assert_eq!(comments[0]["author"], "mcp-commenter");
    assert_eq!(comments[0].get("body"), None, "{list_json}");
    assert_eq!(comments[1]["id"], "c1-r1");
    assert_eq!(comments[1]["reply_to"], "c1", "{list_json}");
    assert_eq!(list_json["total"], 2, "{list_json}");
    assert_eq!(list_json["limit"], 20, "the wire default caps the window");
    assert_eq!(list_json["version"], version);

    // Bodies read back through `show`.
    let shown = call_comments(
        &client,
        json!({"target": &id, "op": "show", "comment_id": "c1"}),
    )
    .await?;
    let shown_json = shown.structured_content.expect("structured content");
    assert_eq!(
        shown_json["comment"]["body"], "First question",
        "{shown_json}"
    );
    let reply_shown = call_comments(
        &client,
        json!({"target": &id, "op": "show", "comment_id": "c1-r1"}),
    )
    .await?;
    let reply_json = reply_shown.structured_content.expect("structured content");
    assert_eq!(reply_json["comment"]["body"], "Good answer", "{reply_json}");

    // The file carries the canonical anchored-markdown section: the element
    // headings, the attribution line with the author, and the reply as a
    // level-4 element.
    let vault = Vault::discover(&root).expect("discover vault");
    let doc_path = nask_core::doc::read_doc(&vault, &id)
        .expect("read doc")
        .path;
    let file = fs::read_to_string(&doc_path)?;
    assert!(file.contains("## Comments"), "{file}");
    assert!(file.contains("### comment-c1"), "{file}");
    assert!(file.contains("#### comment-c1-r1"), "{file}");
    assert!(
        file.contains("mcp-commenter,"),
        "author from the chain: {file}"
    );

    // An empty body is a loud rejection through the comments tool.
    let empty = call_comments(&client, json!({"target": &id, "op": "add", "body": "   "})).await?;
    assert!(empty.is_error.unwrap_or(false), "empty body must fail");
    assert!(
        first_text(&empty).contains("empty"),
        "{}",
        first_text(&empty)
    );

    // A reply to a nested reply is rejected (one level deep).
    let nested = call_comments(
        &client,
        json!({"target": &id, "op": "add", "body": "too deep", "reply_to": "c1-r1"}),
    )
    .await?;
    assert!(nested.is_error.unwrap_or(false), "nested reply must fail");
    assert!(
        first_text(&nested).contains("one level deep"),
        "{}",
        first_text(&nested)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_section_read_add_move_delete_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("sections");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A doc with a nested heading tree.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Sections",
                "body": "# Alpha\n\n## Beta\n\nb\n\n### Gamma\n\ng\n\n## Delta\n\nd\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut version = read_version(&client, &id).await?;

    // read returns the exact section bytes, children included; a nested
    // path narrows to the subsection. (The created doc carries an auto
    // `## History` section appended after Delta, so the top section's
    // exact tail is not asserted.)
    let read = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "section", "section": ["Alpha"]}),
        )))
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("read");
    let top = read_json["content"].as_str().expect("content");
    assert!(
        top.starts_with("# Alpha\n\n## Beta\n\nb\n\n### Gamma\n\ng\n\n## Delta\n\nd\n"),
        "{top}"
    );
    assert!(top.contains("## History"), "{top}");

    let nested = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "section", "section": ["Alpha", "Beta"]}),
        )))
        .await?;
    assert!(!nested.is_error.unwrap_or(false), "{}", first_text(&nested));
    assert_eq!(
        nested.structured_content.expect("nested")["content"],
        "## Beta\n\nb\n\n### Gamma\n\ng\n\n"
    );

    // add after Alpha derives the child level (2) and appends at the end
    // of Alpha's section (Delta is Alpha's last child) — via the folded
    // `section_add` element op.
    let added = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_add", "path": ["Alpha"], "position": "after",
                "content": "### Gamma2\ng2\n"}]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let add_json = added.structured_content.expect("add result");
    version = add_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    assert_eq!(
        add_json["elements"][0]["details"][0], r#"added section "Gamma2" after ["Alpha"]"#,
        "the porcelain phrase rides the element report"
    );
    let file = fs::read_to_string(doc_path(&root, "sections"))?;
    assert!(
        // The section block self-canonicalizes — the inserted
        // heading carries the blank line below it (MD022), however the
        // caller wrote the content
        file.contains("## Gamma2\n\ng2\n"),
        "first heading level normalized to 2: {file}"
    );

    // add at end makes a sibling of the last real section, ignoring the
    // path: the doc ends in `## Delta` (level 2), so the
    // caller's `# Zeta` normalizes to `## Zeta`, never a second `#` title.
    let added_end = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_add", "position": "end", "content": "# Zeta\nz\n"}]),
        false,
    )
    .await?;
    assert!(
        !added_end.is_error.unwrap_or(false),
        "{}",
        first_text(&added_end)
    );
    let added_end_json = added_end.structured_content.expect("add end");
    version = added_end_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    assert_eq!(
        added_end_json["elements"][0]["details"][0],
        "added section \"Zeta\" at end of document",
    );
    let file = fs::read_to_string(doc_path(&root, "sections"))?;
    assert!(
        file.lines().any(|line| line == "## Zeta"),
        "the end section adopts the last section's level (2): {file}"
    );

    // move Beta (with its child Gamma) after Delta: the whole subtree
    // travels, so Gamma stays inside Beta after the move.
    let moved = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_move", "from": ["Alpha", "Beta"], "to": ["Alpha", "Delta"]}]),
        false,
    )
    .await?;
    assert!(!moved.is_error.unwrap_or(false), "{}", first_text(&moved));
    let moved_json = moved.structured_content.expect("move");
    assert_eq!(moved_json["changed"], true);
    version = moved_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    let beta = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "section", "section": ["Alpha", "Beta"]}),
        )))
        .await?;
    assert!(!beta.is_error.unwrap_or(false), "{}", first_text(&beta));
    assert_eq!(
        beta.structured_content.expect("beta")["content"],
        "## Beta\n\nb\n\n### Gamma\n\ng\n\n"
    );

    // Moving a section after itself is a byte-stable no-op (changed false).
    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_move", "from": ["Alpha", "Beta"], "to": ["Alpha", "Beta"]}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    let noop_json = noop.structured_content.expect("noop");
    assert_eq!(noop_json["changed"], false);
    version = noop_json["version"].as_str().expect("version").to_string();

    // delete Gamma; a later read of the path errors loudly.
    let deleted = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_delete", "path": ["Alpha", "Beta", "Gamma"]}]),
        false,
    )
    .await?;
    assert!(
        !deleted.is_error.unwrap_or(false),
        "{}",
        first_text(&deleted)
    );
    let deleted_json = deleted.structured_content.expect("delete");
    assert_eq!(
        deleted_json["elements"][0]["details"][0],
        r#"deleted section ["Alpha", "Beta", "Gamma"]"#,
    );
    version = deleted_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    let gone = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "section", "section": ["Alpha", "Beta", "Gamma"]}),
        )))
        .await?;
    assert!(gone.is_error.unwrap_or(false), "deleted section must error");
    assert!(
        first_text(&gone).contains("section not found"),
        "{}",
        first_text(&gone)
    );

    // Errors: unknown section (read/move/delete) and content without a
    // heading (add) all fail loudly and name the operation.
    let unknown = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "section", "section": ["Nope"]}),
        )))
        .await?;
    assert!(
        unknown.is_error.unwrap_or(false),
        "missing section must fail"
    );
    assert!(
        first_text(&unknown).contains("section not found"),
        "{}",
        first_text(&unknown)
    );
    let no_heading = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_add", "position": "end", "content": "just text\n"}]),
        false,
    )
    .await?;
    assert!(
        no_heading.is_error.unwrap_or(false),
        "content without a heading must fail"
    );
    assert!(
        first_text(&no_heading).contains("section_add"),
        "{}",
        first_text(&no_heading)
    );
    let bad_position = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_add", "position": "before", "content": "# X\nx\n"}]),
        false,
    )
    .await?;
    assert!(
        bad_position.is_error.unwrap_or(false),
        "bad position must fail"
    );

    // `after` with an unresolvable path must error loudly — no silent
    // append at the end of the doc, and no write to the file.
    let after_missing = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "section_add", "path": ["NoSuchSection"], "position": "after",
                "content": "# X\nx\n"}]),
        false,
    )
    .await?;
    assert!(
        after_missing.is_error.unwrap_or(false),
        "missing anchor must fail"
    );
    assert!(
        first_text(&after_missing).contains("section not found"),
        "{}",
        first_text(&after_missing)
    );
    let file = fs::read_to_string(doc_path(&root, "sections"))?;
    assert!(!file.contains("# X"), "doc must be untouched: {file}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_section_mutators_reject_missing_and_stale_versions_before_target() -> anyhow::Result<()>
{
    let root = temp_vault("section-version-errors");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Section version errors",
                "body": "# Alpha\n\nintro\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let path = doc_path(&root, "section-version-errors");
    let before = fs::read_to_string(&path)?;

    let missing = call_edit_elements(
        &client,
        &id,
        "",
        json!([{"op": "section_add", "position": "after", "path": ["NoSuchSection"],
                "content": "# New\n\nbody\n"}]),
        false,
    )
    .await?;
    assert!(
        missing.is_error.unwrap_or(false),
        "missing version must fail"
    );
    assert!(
        first_text(&missing).contains("version"),
        "{}",
        first_text(&missing)
    );
    assert_eq!(before, fs::read_to_string(&path)?);

    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "section_add", "position": "after", "path": ["NoSuchSection"],
                "content": "# New\n\nbody\n"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale version must fail");
    let message = first_text(&stale);
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    assert!(!message.contains("section not found"), "{message}");
    assert_eq!(before, fs::read_to_string(&path)?);

    teardown(server_handle, client).await;
    Ok(())
}

// Element wrappers: each tool (item_add,
// callout_add, link_add/edit/remove, wikilink_add/edit/remove,
// codeblock_add/edit/remove, details_add/edit/remove,
// frontmatter_set/set_json/remove, category_set) MUST require a
// caller `version`; a missing token is a JSON-Schema validation
// error and a stale token is a tool-level error before any write.
// Successful writes advance the version.

/// Helper: build a doc via the MCP `doc_create` tool and return its id.
async fn create_doc_via_mcp(
    client: &Client,
    doc_type: &str,
    title: &str,
    body: &str,
) -> anyhow::Result<String> {
    let result = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": doc_type,
                "title": title,
                "body": body
            }))),
        )
        .await?;
    anyhow::ensure!(
        !result.is_error.unwrap_or(false),
        "doc_create failed: {}",
        first_text(&result)
    );
    Ok(result.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string())
}

#[tokio::test]
async fn doc_item_add_rejects_stale_version_before_target() -> anyhow::Result<()> {
    let root = temp_vault("item-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Item version", "# Notes\n").await?;
    let path = doc_path(&root, "item-version");
    let before = fs::read_to_string(&path)?;

    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "item_add", "path": ["NoSuchSection"], "item": "x"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale version must fail");
    let msg = first_text(&stale);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "item_add", "path": ["Notes"], "item": "x"}]),
        false,
    )
    .await?;
    assert!(
        !ok.is_error.unwrap_or(false),
        "valid add: {}",
        first_text(&ok)
    );
    let new_version = ok.structured_content.expect("ok")["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_callout_add_rejects_stale_version_before_target() -> anyhow::Result<()> {
    let root = temp_vault("callout-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Callout version", "# Notes\n").await?;
    let path = doc_path(&root, "callout-version");
    let before = fs::read_to_string(&path)?;

    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "callout_add", "path": ["NoSuchSection"], "kind": "NOTE", "text": "t"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale version must fail");
    let msg = first_text(&stale);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "callout_add", "path": ["Notes"], "kind": "NOTE", "text": "t"}]),
        false,
    )
    .await?;
    assert!(
        !ok.is_error.unwrap_or(false),
        "valid add: {}",
        first_text(&ok)
    );
    let new_version = ok.structured_content.expect("ok")["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_link_add_edit_remove_reject_stale_version_before_target() -> anyhow::Result<()> {
    let root = temp_vault("link-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Link version", "# Notes\n").await?;
    let path = doc_path(&root, "link-version");
    let before = fs::read_to_string(&path)?;

    // Re-pointed to the unified `edit` tool's element ops: the mandatory
    // version gate rides the batch and rejects BEFORE the op constructor
    // runs (the stale token wins over the missing section).
    let stale_add = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "link_add", "path": ["NoSuchSection"], "label": "site",
                "uri": "https://example.test"}]),
        false,
    )
    .await?;
    assert!(stale_add.is_error.unwrap_or(false), "stale add must fail");
    let msg = first_text(&stale_add);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "label": "site",
                "uri": "https://example.test"}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    let ok_result = ok.structured_content.expect("ok");
    assert_eq!(ok_result["elements"][0]["op"], "link_add");
    let new_version = ok_result["version"].as_str().expect("version").to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "link_edit", "path": ["Notes"], "index": 1,
                "label": "renamed"}]),
        false,
    )
    .await?;
    assert!(stale_edit.is_error.unwrap_or(false), "stale edit must fail");
    let msg = first_text(&stale_edit);
    assert!(msg.contains("stale"), "{msg}");

    let stale_remove = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "link_remove", "path": ["Notes"], "index": 1}]),
        false,
    )
    .await?;
    assert!(
        stale_remove.is_error.unwrap_or(false),
        "stale remove must fail"
    );
    let msg = first_text(&stale_remove);
    assert!(msg.contains("stale"), "{msg}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_wikilink_add_edit_remove_reject_stale_version_before_target() -> anyhow::Result<()> {
    let root = temp_vault("wikilink-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let _target_id = create_doc_via_mcp(&client, "doc", "WikiTarget", "# T\n").await?;
    let id = create_doc_via_mcp(&client, "doc", "Wikilink version", "# Notes\n").await?;
    let path = doc_path(&root, "wikilink-version");
    let before = fs::read_to_string(&path)?;

    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "wikilink_add", "path": ["NoSuchSection"], "target": "wikitarget"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale add must fail");
    let msg = first_text(&stale);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "wikilink_add", "path": ["Notes"], "target": "wikitarget"}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    let ok_result = ok.structured_content.expect("ok");
    assert_eq!(ok_result["elements"][0]["op"], "wikilink_add");
    let new_version = ok_result["version"].as_str().expect("version").to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "wikilink_edit", "path": ["Notes"], "index": 1,
                "target": "wikitarget"}]),
        false,
    )
    .await?;
    assert!(stale_edit.is_error.unwrap_or(false), "stale edit must fail");
    let msg = first_text(&stale_edit);
    assert!(msg.contains("stale"), "{msg}");

    let stale_remove = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "wikilink_remove", "path": ["Notes"], "index": 1}]),
        false,
    )
    .await?;
    assert!(
        stale_remove.is_error.unwrap_or(false),
        "stale remove must fail"
    );
    let msg = first_text(&stale_remove);
    assert!(msg.contains("stale"), "{msg}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_codeblock_add_edit_remove_reject_stale_version() -> anyhow::Result<()> {
    let root = temp_vault("codeblock-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(
        &client,
        "doc",
        "Codeblock version",
        "# Code\n\n```rust\nlet a = 1;\n```\n",
    )
    .await?;
    let path = doc_path(&root, "codeblock-version");
    let before = fs::read_to_string(&path)?;

    let stale_add = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "codeblock_add", "lang": "rust", "content": "let b = 2;"}]),
        false,
    )
    .await?;
    assert!(stale_add.is_error.unwrap_or(false), "stale add must fail");
    let msg = first_text(&stale_add);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "codeblock_add", "lang": "rust", "content": "let b = 2;"}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    let new_version = ok.structured_content.expect("ok")["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "codeblock_edit", "index": 1, "content": "let c = 3;"}]),
        false,
    )
    .await?;
    assert!(stale_edit.is_error.unwrap_or(false), "stale edit must fail");
    let msg = first_text(&stale_edit);
    assert!(msg.contains("stale"), "{msg}");

    let stale_remove = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "codeblock_remove", "index": 1}]),
        false,
    )
    .await?;
    assert!(
        stale_remove.is_error.unwrap_or(false),
        "stale remove must fail"
    );
    let msg = first_text(&stale_remove);
    assert!(msg.contains("stale"), "{msg}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_details_add_edit_remove_reject_stale_version() -> anyhow::Result<()> {
    let root = temp_vault("details-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Details version", "# Details\n").await?;
    let path = doc_path(&root, "details-version");
    let before = fs::read_to_string(&path)?;

    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "details_add", "summary": "why?", "content": "because."}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale add must fail");
    let msg = first_text(&stale);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "details_add", "summary": "why?", "content": "because."}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    let new_version = ok.structured_content.expect("ok")["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "details_edit", "index": 1, "summary": "renamed"}]),
        false,
    )
    .await?;
    assert!(stale_edit.is_error.unwrap_or(false), "stale edit must fail");
    let msg = first_text(&stale_edit);
    assert!(msg.contains("stale"), "{msg}");

    let stale_remove = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "details_remove", "index": 1}]),
        false,
    )
    .await?;
    assert!(
        stale_remove.is_error.unwrap_or(false),
        "stale remove must fail"
    );
    let msg = first_text(&stale_remove);
    assert!(msg.contains("stale"), "{msg}");

    teardown(server_handle, client).await;
    Ok(())
}
/// The element-op seam runs the schema/conformance delta gate, and a
/// newly missing mandatory field with NO path role is an artifact
/// finding — the write lands with the SCHEMA warning on the payload,
/// and the dry-run route reports the same warning while writing
/// nothing.
#[tokio::test]
async fn edit_elements_apply_a_new_mandatory_field_error_with_a_warning() -> anyhow::Result<()> {
    let root = temp_vault("element-schema-delta");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // The finding's config: `owner` declared mandatory on the `doc` type.
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\n",
    )?;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Schema delta target",
                "body": "# Target\n\nbody\n",
                "fields": {"owner": "alice"}
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let path = doc_path(&root, "schema-delta-target");
    let before = fs::read_to_string(&path)?;
    let version = read_version(&client, &id).await?;

    // The dry-run route reports the same warning and writes nothing. (It
    // runs first: once `owner` is null the doc is schema-invalid, and
    // the typed resolver classifies such docs as plain Markdown — the id
    // stops resolving.)
    let dry = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "frontmatter_set", "field": "owner", "value": "null"}]),
        true,
    )
    .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry_payload = dry.structured_content.expect("structured content");
    assert!(
        dry_payload["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| warning["rule"] == "SCHEMA")),
        "{dry_payload:?}"
    );
    assert_eq!(
        fs::read_to_string(&path)?,
        before,
        "a dry run lands zero bytes"
    );

    // The NEW mandatory-field finding rides the payload; the write lands.
    let applied = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "frontmatter_set", "field": "owner", "value": "null"}]),
        false,
    )
    .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "{}",
        first_text(&applied)
    );
    let payload = applied.structured_content.expect("structured content");
    let warnings = payload["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings[0]["rule"], "SCHEMA", "{payload:?}");
    assert_eq!(warnings[0]["fix"], "edit", "{payload:?}");
    assert!(
        warnings[0]["message"]
            .as_str()
            .is_some_and(|message| message.contains("owner")),
        "{payload:?}"
    );
    let after = fs::read_to_string(&path)?;
    assert!(
        after.contains("owner: null"),
        "the demoted write lands: {after}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_comment_add_rejects_stale_version() -> anyhow::Result<()> {
    let root = temp_vault_with_actor("comment-stale", "mcp-commenter");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Stale comment target",
                "body": "# Target\n\nbody\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // A stale token must reject through the comments seam's mutation
    // gate, carrying both tokens.
    let stale = call_comments(
        &client,
        json!({
            "target": &id,
            "op": "add",
            "body": "too late",
            "expect_version": "stale-token",
        }),
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale must fail");
    let text = first_text(&stale);
    assert!(
        text.contains("you sent stale-token") && text.contains("current is"),
        "both tokens carried: {text}"
    );

    // The fresh route lands.
    let version = read_version(&client, &id).await?;
    let ok = call_comments(
        &client,
        json!({"target": &id, "op": "add", "body": "on time", "expect_version": version}),
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_frontmatter_set_set_json_remove_reject_stale_version() -> anyhow::Result<()> {
    let root = temp_vault("frontmatter-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "FM version", "# Body\n").await?;
    let path = doc_path(&root, "fm-version");
    let before = fs::read_to_string(&path)?;

    // Re-pointed to the unified `edit` tool's element ops:
    // the mandatory version gate now rides the batch (expected/current
    // tokens preserved in each verdict).
    let stale_set = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "frontmatter_set", "field": "tag", "value": "alpha"}]),
        false,
    )
    .await?;
    assert!(stale_set.is_error.unwrap_or(false), "stale set must fail");
    let msg = first_text(&stale_set);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let stale_set_json = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "frontmatter_set_json", "json": "{\"tag\":\"alpha\"}"}]),
        false,
    )
    .await?;
    assert!(
        stale_set_json.is_error.unwrap_or(false),
        "stale set-json must fail"
    );
    let msg = first_text(&stale_set_json);
    assert!(msg.contains("stale"), "{msg}");

    let stale_remove = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "frontmatter_remove", "field": "tag"}]),
        false,
    )
    .await?;
    assert!(
        stale_remove.is_error.unwrap_or(false),
        "stale remove must fail"
    );
    let msg = first_text(&stale_remove);
    assert!(msg.contains("stale"), "{msg}");

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "frontmatter_set", "field": "tag", "value": "alpha"}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    let ok_result = ok.structured_content.expect("ok");
    assert_eq!(ok_result["elements"][0]["op"], "frontmatter_set");
    let new_version = ok_result["version"].as_str().expect("version").to_string();
    assert_ne!(new_version, version, "version advances on success");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_category_set_rejects_stale_version() -> anyhow::Result<()> {
    let root = temp_vault("category-version-mcp");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Category version",
                "category": "standards"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let path = root.join("docs/research/standards/category-version.md");
    let before = fs::read_to_string(&path)?;

    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "category_set", "category": "alpha"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale set must fail");
    let msg = first_text(&stale);
    assert!(msg.contains("stale"), "{msg}");
    assert_eq!(before, fs::read_to_string(&path)?);

    let version = read_version(&client, &id).await?;
    let ok = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "category_set", "category": "alpha"}]),
        false,
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));

    teardown(server_handle, client).await;
    Ok(())
}

/// The five frontmatter tools: `get/set/set_json/remove/list`
/// with 1:1 CLI parity. Exercises YAML value semantics, quoted storage,
/// JSON-object merging, and the no-op write guarantee.
#[tokio::test]
async fn doc_frontmatter_tools_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("frontmatter");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "FM tools"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut version = read_version(&client, &id).await?;

    // get on a missing field: no inventory entry (the retired tool's
    // `present: false` semantics).
    let missing = mcp_frontmatter_get(&client, &id, "nope").await?;
    assert_eq!(missing, None);

    // set: YAML value semantics (flow list), string fallback for a
    // comment-only value, and quoted storage for strings needing it.
    let set_list = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "tags", "value": "[a, b]" }]),
        false,
    )
    .await?;
    assert!(
        !set_list.is_error.unwrap_or(false),
        "{}",
        first_text(&set_list)
    );
    assert_eq!(set_list.structured_content.expect("set")["changed"], true);
    version = read_version(&client, &id).await?;
    let set_hash = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "note", "value": "# hash" }]),
        false,
    )
    .await?;
    assert!(
        !set_hash.is_error.unwrap_or(false),
        "{}",
        first_text(&set_hash)
    );
    version = read_version(&client, &id).await?;
    let set_colon = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "colonized", "value": "value:with:colons" }]),
        false,
    )
    .await?;
    assert!(
        !set_colon.is_error.unwrap_or(false),
        "{}",
        first_text(&set_colon)
    );
    version = read_version(&client, &id).await?;
    let set_unicode = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "uni", "value": "ünïcødé 日本語" }]),
        false,
    )
    .await?;
    assert!(
        !set_unicode.is_error.unwrap_or(false),
        "{}",
        first_text(&set_unicode)
    );
    version = read_version(&client, &id).await?;

    // get returns the YAML-serialized values (quoted when needed) —
    // the meta view's inventory serves the single-field lookup.
    for (field, expected) in [
        ("tags", "- a\n- b"),
        ("note", "'# hash'"),
        ("colonized", "value:with:colons"),
        ("uni", "ünïcødé 日本語"),
    ] {
        let got = mcp_frontmatter_get(&client, &id, field).await?;
        assert_eq!(got, Some(expected.to_string()), "get {field}");
    }

    // string: true forces a scalar string ("3" stays text).
    let forced = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "count", "value": "3", "string": true }]),
        false,
    )
    .await?;
    assert!(!forced.is_error.unwrap_or(false), "{}", first_text(&forced));
    version = read_version(&client, &id).await?;
    let got = mcp_frontmatter_get(&client, &id, "count").await?;
    assert_eq!(got, Some("'3'".to_string()));

    // set_json merges a nested object; keys report the merged set.
    let merged = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set_json", "json": r#"{"a":1,"nested":{"b":true}}"# }]),
        false,
    )
    .await?;
    assert!(!merged.is_error.unwrap_or(false), "{}", first_text(&merged));
    let merged_json = merged.structured_content.expect("merged");
    assert_eq!(merged_json["changed"], true);
    // The merged keys travel on the element report.
    assert_eq!(merged_json["elements"][0]["keys"], json!(["a", "nested"]));
    version = read_version(&client, &id).await?;
    let got = mcp_frontmatter_get(&client, &id, "nested").await?;
    assert_eq!(got, Some("b: true".to_string()));

    // A no-op set (same value) reports changed false and writes nothing.
    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "tags", "value": "[a, b]" }]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    assert_eq!(noop.structured_content.expect("noop")["changed"], false);
    version = read_version(&client, &id).await?;

    // list reports every field in key order — the meta view IS the
    // inventory.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "meta"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let fields = listed.structured_content.expect("list")["fields"]
        .as_array()
        .expect("fields array")
        .clone();
    let names: Vec<String> = fields
        .iter()
        .map(|field| field["key"].as_str().unwrap_or_default().to_string())
        .collect();
    for expected in ["tags", "note", "colonized", "uni", "count", "a", "nested"] {
        assert!(
            names.contains(&expected.to_string()),
            "list missing {expected}: {names:?}"
        );
    }

    // remove deletes the field; a second remove is a no-op (changed
    // false).
    let removed = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_remove", "field": "uni" }]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    assert_eq!(removed.structured_content.expect("remove")["changed"], true);
    version = read_version(&client, &id).await?;
    let removed_again = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_remove", "field": "uni" }]),
        false,
    )
    .await?;
    assert!(
        !removed_again.is_error.unwrap_or(false),
        "{}",
        first_text(&removed_again)
    );
    assert_eq!(
        removed_again.structured_content.expect("remove again")["changed"],
        false
    );

    // Quoted storage lands in the .md file itself.
    let file = fs::read_to_string(doc_path(&root, "fm-tools"))?;
    assert!(file.contains("note: \"# hash\""), "quoted storage: {file}");

    // Errors: malformed YAML value, non-object JSON, malformed JSON, and
    // an unknown doc all fail loudly. The version kept current above
    // still satisfies the mandatory-version guard, so the actual
    // payload/check is the asserted subject.
    let bad_yaml = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "bad", "value": "[a, b" }]),
        false,
    )
    .await?;
    assert!(
        bad_yaml.is_error.unwrap_or(false),
        "malformed YAML must fail"
    );
    assert!(
        first_text(&bad_yaml).contains("--string"),
        "{}",
        first_text(&bad_yaml)
    );
    let not_object = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set_json", "json": "[1]" }]),
        false,
    )
    .await?;
    assert!(not_object.is_error.unwrap_or(false), "non-object must fail");
    let bad_json = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set_json", "json": "{bad" }]),
        false,
    )
    .await?;
    assert!(bad_json.is_error.unwrap_or(false), "bad JSON must fail");
    let unknown = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "nope", "view": "meta"}))),
        )
        .await?;
    assert!(unknown.is_error.unwrap_or(false), "unknown doc must fail");

    teardown(server_handle, client).await;
    Ok(())
}

/// The guard: `doc_frontmatter_set` / `doc_frontmatter_set_json`
/// reject the tool-managed keys (`id`, `type`) loudly — a well-formed
/// id value is reserved, a malformed id is an id-format error — and
/// never touch the doc (identity intact, doc still readable).
#[tokio::test]
async fn doc_frontmatter_set_reserved_keys_rejected() -> anyhow::Result<()> {
    let root = temp_vault("frontmatter-guard");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Guard"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let version = read_version(&client, &id).await?;

    // A well-formed id value is reserved (tool-managed).
    let reserved_id = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "id", "value": "TEST-hacked" }]),
        false,
    )
    .await?;
    assert!(reserved_id.is_error.unwrap_or(false), "id is reserved");
    assert!(
        first_text(&reserved_id).contains("reserved"),
        "{}",
        first_text(&reserved_id)
    );

    // A malformed id value is an id-format error.
    let bad_id = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "id", "value": "abc" }]),
        false,
    )
    .await?;
    assert!(bad_id.is_error.unwrap_or(false), "bad id must fail");
    assert!(
        first_text(&bad_id).contains("invalid id format"),
        "{}",
        first_text(&bad_id)
    );

    // `type` is reserved on both tools, as is `id` through set_json.
    let reserved_type = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "type", "value": "doc" }]),
        false,
    )
    .await?;
    assert!(reserved_type.is_error.unwrap_or(false), "type is reserved");
    assert!(
        first_text(&reserved_type).contains("reserved"),
        "{}",
        first_text(&reserved_type)
    );
    let json_type = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set_json", "json": r#"{"type": "doc"}"# }]),
        false,
    )
    .await?;
    assert!(json_type.is_error.unwrap_or(false), "json type is reserved");
    let json_id = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set_json", "json": r#"{"id": "TEST-hacked"}"# }]),
        false,
    )
    .await?;
    assert!(json_id.is_error.unwrap_or(false), "json id is reserved");

    // Nothing was written: the doc is still readable under its real id
    // and its id/type are unchanged on disk.
    let check = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": id, "view": "meta"}))),
        )
        .await?;
    assert!(!check.is_error.unwrap_or(false), "{}", first_text(&check));
    let file = fs::read_to_string(doc_path(&root, "guard"))?;
    assert!(
        file.contains(&format!("id: \"{id}\"")),
        "id unchanged: {file}"
    );
    assert!(file.contains("type: \"doc\""), "type unchanged: {file}");

    teardown(server_handle, client).await;
    Ok(())
}

/// The removal guard: the `frontmatter_remove` element op refuses the
/// tool-managed keys — reserved identity/auto/title/type names and
/// schema-declared fields such as `status` — loudly, leaving the doc
/// byte-identical; a custom field still removes.
#[tokio::test]
async fn doc_frontmatter_remove_rejects_managed_keys() -> anyhow::Result<()> {
    let root = temp_vault("frontmatter-remove-guard");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Remove Guard", "# Body\n").await?;
    let path = doc_path(&root, "remove-guard");
    let before = fs::read_to_string(&path)?;
    let version = read_version(&client, &id).await?;

    for key in ["id", "type", "title", "created", "updated", "status"] {
        let result = call_edit_elements(
            &client,
            &id,
            &version,
            json!([{"op": "frontmatter_remove", "field": key}]),
            false,
        )
        .await?;
        assert!(
            result.is_error.unwrap_or(false),
            "removing {key} must be rejected: {}",
            first_text(&result)
        );
        let text = first_text(&result);
        assert!(
            text.contains(key) && text.contains("cannot be removed via frontmatter remove"),
            "the rejection names {key} and the surface: {text}"
        );
        assert!(
            text.contains("choose an unreserved field name"),
            "the reserved-field suggestion rides the rejection: {text}"
        );
        assert_eq!(
            fs::read_to_string(&path)?,
            before,
            "removing {key} writes zero bytes"
        );
    }

    let set = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_set", "field": "owner", "value": "alice" }]),
        false,
    )
    .await?;
    assert!(!set.is_error.unwrap_or(false), "{}", first_text(&set));
    let version = read_version(&client, &id).await?;
    let removed = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "frontmatter_remove", "field": "owner" }]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    assert!(
        !fs::read_to_string(&path)?.contains("owner:"),
        "custom field removed"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_table_rows_insert_row_insert_column_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("tables");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Tables",
                "body": "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut version = read_version(&client, &id).await?;

    // rows reports header + data, trimmed — via read(view=table), the
    // The fold successor of doc_table_rows.
    let rows = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "table", "section": ["Report"]}),
        )))
        .await?;
    assert!(!rows.is_error.unwrap_or(false), "{}", first_text(&rows));
    let rows_json = rows.structured_content.expect("rows");
    assert_eq!(rows_json["view"], "table", "{rows_json}");
    assert_eq!(rows_json["header"], json!(["Name", "Qty"]));
    assert_eq!(rows_json["rows"], json!([["a", "1"], ["b", "2"]]));

    // insert-row appends and re-renders compactly (single
    // spaces, no width padding — the MD060 compact target shape; the
    // file byte check below asserts it). Via the folded
    // `table_insert_row` element op: the round-trip
    // cells come from the read(view=table) read.
    let inserted = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "table_insert_row", "path": ["Report"], "row": ["日本語", "10"]}]),
        false,
    )
    .await?;
    assert!(
        !inserted.is_error.unwrap_or(false),
        "{}",
        first_text(&inserted)
    );
    let ins_json = inserted.structured_content.expect("insert result");
    version = ins_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    assert_eq!(ins_json["changed"], true);
    assert_eq!(
        ins_json["elements"][0]["details"][0], r#"inserted row into table in section ["Report"]"#,
        "the porcelain phrase rides the element report"
    );
    let file = fs::read_to_string(doc_path(&root, "tables"))?;
    assert!(
        file.contains("| 日本語 | 10 |"),
        "CJK cell compact, single spaces (MD060-clean): {file}"
    );

    // Appending the same last row again is a byte-stable no-op.
    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "table_insert_row", "path": ["Report"], "row": ["日本語", "10"]}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    let noop_json = noop.structured_content.expect("noop");
    assert_eq!(noop_json["changed"], false);
    assert_eq!(
        noop_json["elements"][0]["details"][0],
        "row already present (unchanged)",
    );
    version = noop_json["version"].as_str().expect("version").to_string();

    // insert-column appends one cell per data row.
    let column = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "table_insert_column", "path": ["Report"], "header": "Status",
                "values": ["ok", "done", "wip"]}]),
        false,
    )
    .await?;
    assert!(!column.is_error.unwrap_or(false), "{}", first_text(&column));
    let col_json = column.structured_content.expect("column");
    version = col_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    assert_eq!(col_json["changed"], true);
    assert_eq!(
        col_json["elements"][0]["details"][0],
        r#"inserted column "Status" into table in section ["Report"]"#,
    );

    // Errors: wrong cell count (row/values), missing table; an existing
    // column header is a no-op, not an error.
    let bad_row = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "table_insert_row", "path": ["Report"], "row": ["only-one"]}]),
        false,
    )
    .await?;
    assert!(
        bad_row.is_error.unwrap_or(false),
        "1 cell vs 3 cols must fail"
    );
    assert!(
        first_text(&bad_row).contains("table_insert_row"),
        "{}",
        first_text(&bad_row)
    );
    let bad_values = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "table_insert_column", "path": ["Report"], "header": "Extra",
                "values": ["x"]}]),
        false,
    )
    .await?;
    assert!(
        bad_values.is_error.unwrap_or(false),
        "1 value vs 3 rows must fail"
    );
    let existing = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "table_insert_column", "path": ["Report"], "header": "Status",
                "values": ["x", "y", "z"]}]),
        false,
    )
    .await?;
    assert!(
        !existing.is_error.unwrap_or(false),
        "existing column is a no-op, not an error"
    );
    assert_eq!(
        existing.structured_content.expect("existing")["changed"],
        false
    );
    let no_table = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": id, "view": "table", "section": ["Nope"]}),
        )))
        .await?;
    assert!(
        no_table.is_error.unwrap_or(false),
        "missing section must fail"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_item_and_callout_add_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("elements");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Elements",
                "body": "# Ops\n\n- one\n- two\n\n> [!NOTE]\n> existing\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut version = read_version(&client, &id).await?;

    // item add appends to the last list (default bullet `-`) — via the
    // folded `item_add` element op.
    let item = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "item_add", "path": ["Ops"], "item": "three"}]),
        false,
    )
    .await?;
    assert!(!item.is_error.unwrap_or(false), "{}", first_text(&item));
    let item_json = item.structured_content.expect("item");
    assert_eq!(
        item_json["elements"][0]["details"][0], r#"added list item "three" to section ["Ops"]"#,
        "the porcelain phrase rides the element report"
    );
    let file = fs::read_to_string(doc_path(&root, "elements"))?;
    assert!(file.contains("- three\n"), "{file}");
    version = read_version(&client, &id).await?;

    // Ordered insertion with an explicit numbered bullet.
    let numbered = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "item_add", "path": ["Ops"], "item": "first", "bullet": "1."}]),
        false,
    )
    .await?;
    assert!(
        !numbered.is_error.unwrap_or(false),
        "{}",
        first_text(&numbered)
    );
    let file = fs::read_to_string(doc_path(&root, "elements"))?;
    assert!(file.contains("1. first\n"), "ordered list starts: {file}");
    version = read_version(&client, &id).await?;

    // callout add appends a NOTE with a blank-line-safe body.
    let callout = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "callout_add", "path": ["Ops"], "kind": "warning",
                "text": "mind\n\nthe gap"}]),
        false,
    )
    .await?;
    assert!(
        !callout.is_error.unwrap_or(false),
        "{}",
        first_text(&callout)
    );
    let callout_json = callout.structured_content.expect("callout");
    assert_eq!(
        callout_json["elements"][0]["details"][0], r#"added WARNING callout to section ["Ops"]"#,
        "the kind is uppercased like the porcelain"
    );
    let file = fs::read_to_string(doc_path(&root, "elements"))?;
    assert!(
        file.contains("> [!WARNING]\n> mind\n>\n> the gap\n"),
        "{file}"
    );
    version = read_version(&client, &id).await?;

    // Errors: unknown kind, missing section, empty item.
    let bad_kind = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "callout_add", "path": ["Ops"], "kind": "INFO", "text": "hi"}]),
        false,
    )
    .await?;
    assert!(bad_kind.is_error.unwrap_or(false), "INFO must fail");
    assert!(
        first_text(&bad_kind).contains("callout_add"),
        "{}",
        first_text(&bad_kind)
    );
    let missing = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "item_add", "path": ["Nope"], "item": "x"}]),
        false,
    )
    .await?;
    assert!(
        missing.is_error.unwrap_or(false),
        "missing section must fail"
    );
    assert!(
        first_text(&missing).contains("section not found"),
        "{}",
        first_text(&missing)
    );
    let empty = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "item_add", "path": ["Ops"], "item": " "}]),
        false,
    )
    .await?;
    assert!(empty.is_error.unwrap_or(false), "empty item must fail");
    assert!(
        first_text(&empty).contains("list_item_add"),
        "{}",
        first_text(&empty)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_link_and_wikilink_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("links");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Links",
                "body": "# Notes\n\nintro\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut version = read_version(&client, &id).await?;

    // A second doc gives the first a resolvable relative target.
    let peer = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Peer",
                "body": "# Peer\n\ncontent\n"
            }))),
        )
        .await?;
    assert!(!peer.is_error.unwrap_or(false), "{}", first_text(&peer));

    // link add: vault-relative target, external URL, and the Related
    // section (created at the end) — re-pointed to the unified `edit`
    // tool's element ops.
    let added = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "label": "Peer doc",
                "uri": "docs/knowledge/peer.md"}]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let file = fs::read_to_string(doc_path(&root, "links"))?;
    assert!(file.contains("[Peer doc](./peer.md)"), "{file}");
    version = read_version(&client, &id).await?;

    let external = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "label": "RFC",
                "uri": "https://rfc-editor.org/rfc/rfc9686"}]),
        false,
    )
    .await?;
    assert!(
        !external.is_error.unwrap_or(false),
        "{}",
        first_text(&external)
    );
    version = read_version(&client, &id).await?;

    let related = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "related": true, "label": "Peer",
                "uri": "docs/knowledge/peer.md"}]),
        false,
    )
    .await?;
    assert!(
        !related.is_error.unwrap_or(false),
        "{}",
        first_text(&related)
    );
    let related_report = &related.structured_content.expect("related")["elements"][0];
    assert_eq!(
        related_report["details"][0],
        "added link [Peer](./peer.md) to ## Related"
    );
    let file = fs::read_to_string(doc_path(&root, "links"))?;
    assert!(
        file.contains("## Related\n\n- [Peer](./peer.md)\n"),
        "related section: {file}"
    );
    version = read_version(&client, &id).await?;

    // Validation: unresolvable, self-link, traversal, related+path —
    // each rejected per-op with the dedicated tools' reason texts.
    let unresolvable = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "label": "X",
                "uri": "docs/ghost.md"}]),
        false,
    )
    .await?;
    assert!(unresolvable.is_error.unwrap_or(false), "ghost must fail");
    assert!(
        first_text(&unresolvable).contains("docs/ghost.md"),
        "{}",
        first_text(&unresolvable)
    );
    let self_link = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "label": "Me",
                "uri": "docs/knowledge/links.md"}]),
        false,
    )
    .await?;
    assert!(self_link.is_error.unwrap_or(false), "self-link must fail");
    assert!(
        first_text(&self_link).contains("self"),
        "{}",
        first_text(&self_link)
    );
    // A relative form that resolves is accepted (and canonicalised);
    // the traversal case is a destination that escapes the vault root.
    let traversal = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "label": "X",
                "uri": "../../peer.md"}]),
        false,
    )
    .await?;
    assert!(traversal.is_error.unwrap_or(false), "traversal must fail");
    let related_conflict = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_add", "path": ["Notes"], "related": true,
                "label": "X", "uri": "docs/knowledge/peer.md"}]),
        false,
    )
    .await?;
    assert!(
        related_conflict.is_error.unwrap_or(false),
        "related + path must fail"
    );
    assert!(
        first_text(&related_conflict).contains("no heading path allowed"),
        "the single-site exclusion message: {}",
        first_text(&related_conflict)
    );

    // link list / edit / remove with 1-based indexes (the list read
    // stays a dedicated tool; edit/remove fold into `edit`).
    let listed = client
        .call_tool(CallToolRequestParams::new("elements").with_arguments(args(
            &json!({"target": id, "section": ["Notes"], "view": "link"}),
        )))
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let listed_json = listed.structured_content.expect("links");
    let links = listed_json["items"].as_array().expect("links array");
    // The Related section is a child of `# Notes`, so its link is in the
    // section scope too. The plain links land at the canonical-tail
    // clamp point (before `## History`); `## Related` is
    // created there afterwards (canonical tail order), so the section's
    // own links come first in source order.
    assert_eq!(links.len(), 3, "{links:?}");
    assert_eq!(links[0]["label"], "Peer doc");
    assert_eq!(links[0]["uri"], "./peer.md");
    assert_eq!(links[1]["label"], "RFC");
    assert_eq!(links[2]["label"], "Peer");

    let edited = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_edit", "path": ["Notes"], "index": 1,
                "uri": "docs/knowledge/peer.md#intro"}]),
        false,
    )
    .await?;
    assert!(!edited.is_error.unwrap_or(false), "{}", first_text(&edited));
    let edit_report = &edited.structured_content.expect("edit")["elements"][0];
    assert_eq!(
        edit_report["details"][0],
        r#"updated link 1 in section ["Notes"]"#
    );
    version = read_version(&client, &id).await?;

    let noop = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_edit", "path": ["Notes"], "index": 1,
                "uri": "docs/knowledge/peer.md#intro"}]),
        false,
    )
    .await?;
    assert!(!noop.is_error.unwrap_or(false), "{}", first_text(&noop));
    let noop_report = &noop.structured_content.expect("noop")["elements"][0];
    assert_eq!(noop_report["changed"], false);
    assert_eq!(noop_report["details"][0], "link 1 unchanged");
    version = read_version(&client, &id).await?;

    let removed = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_remove", "path": ["Notes"], "index": 1}]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    let removed_report = &removed.structured_content.expect("removed")["elements"][0];
    assert_eq!(
        removed_report["details"][0],
        r#"removed link 1 from section ["Notes"]"#
    );
    let oob = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "link_remove", "path": ["Notes"], "index": 9}]),
        false,
    )
    .await?;
    assert!(oob.is_error.unwrap_or(false), "index 9 must fail");

    // Wikilinks: add resolves by stem, rejects self-links; list/edit/
    // remove round-trip.
    let version = read_version(&client, &id).await?;
    let wl_add = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "wikilink_add", "path": ["Notes"], "target": "peer",
                "alias": "Peer"}]),
        false,
    )
    .await?;
    assert!(!wl_add.is_error.unwrap_or(false), "{}", first_text(&wl_add));
    let wl_add_report = &wl_add.structured_content.expect("wl add")["elements"][0];
    assert_eq!(wl_add_report["op"], "wikilink_add");
    let file = fs::read_to_string(doc_path(&root, "links"))?;
    assert!(file.contains("[[peer|Peer]]"), "{file}");

    let version = read_version(&client, &id).await?;
    let wl_self = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "wikilink_add", "path": ["Notes"], "target": "links"}]),
        false,
    )
    .await?;
    assert!(wl_self.is_error.unwrap_or(false), "self wikilink must fail");
    assert!(
        first_text(&wl_self).contains("self"),
        "{}",
        first_text(&wl_self)
    );
    let wl_ghost = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "wikilink_add", "path": ["Notes"], "target": "ghost"}]),
        false,
    )
    .await?;
    assert!(wl_ghost.is_error.unwrap_or(false), "ghost must fail");

    let wl_list = client
        .call_tool(CallToolRequestParams::new("elements").with_arguments(args(
            &json!({"target": id, "section": ["Notes"], "view": "wikilink"}),
        )))
        .await?;
    assert!(
        !wl_list.is_error.unwrap_or(false),
        "{}",
        first_text(&wl_list)
    );
    let wl_list_json = wl_list.structured_content.expect("wl list");
    let wl_links = wl_list_json["items"].as_array().expect("wl links array");
    assert_eq!(wl_links.len(), 1);
    assert_eq!(wl_links[0]["target"], "peer");
    assert_eq!(wl_links[0]["alias"], "Peer");

    let version = read_version(&client, &id).await?;
    let wl_edit = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "wikilink_edit", "path": ["Notes"], "index": 1,
                "alias": ""}]),
        false,
    )
    .await?;
    assert!(
        !wl_edit.is_error.unwrap_or(false),
        "{}",
        first_text(&wl_edit)
    );
    let wl_edit_report = &wl_edit.structured_content.expect("wl edit")["elements"][0];
    assert_eq!(
        wl_edit_report["details"][0],
        r#"updated wikilink 1 in section ["Notes"]"#
    );
    let version = read_version(&client, &id).await?;

    let wl_remove = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{"op": "wikilink_remove", "path": ["Notes"], "index": 1}]),
        false,
    )
    .await?;
    assert!(
        !wl_remove.is_error.unwrap_or(false),
        "{}",
        first_text(&wl_remove)
    );
    let file = fs::read_to_string(doc_path(&root, "links"))?;
    assert!(!file.contains("[[peer"), "{file}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_and_list_kind_issue_roundtrip() -> anyhow::Result<()> {
    let (server_handle, client) = spawn_server(Vault::init(&temp_vault("issues"), "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(
                &json!({"title": "NFS hangs", "body": "Mount stalls after sleep."}),
            )),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    let id = created_json["id"].as_str().expect("issue id").to_string();
    assert!(
        id.starts_with("TEST-"),
        "id should use the vault prefix: {id}"
    );
    assert_eq!(created_json["title"], "NFS hangs");
    assert_eq!(created_json["status"], "open");
    assert!(created_json.get("priority").is_none(), "{created_json}");
    assert!(created_json.get("labels").is_none(), "{created_json}");

    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let listed_json = listed.structured_content.expect("structured content");
    let issues = listed_json["issues"].as_array().expect("issues array");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["id"], id);
    assert_eq!(issues[0]["title"], "NFS hangs");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_with_bundled_template_builds_description() -> anyhow::Result<()> {
    let root = temp_vault("issue-template");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Big epic",
                "template": "epic"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    let id = created_json["id"].as_str().expect("issue id").to_string();
    // The template name IS the intent: the shared resolver infers the
    // declared type from it.
    assert_eq!(
        created_json["type"], "epic",
        "template epic must infer type=epic: {created_json}"
    );

    // The Description section carries the bundled epic body, and the issue
    // lands in its status subdir.
    let vault = Vault::discover(&root).expect("discover vault");
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("find issue path");
    let body = fs::read_to_string(&issue_path)?;
    assert!(body.contains("## Goal"), "{body}");
    assert!(body.contains("### Definition of Done"), "{body}");

    // body and template are mutually exclusive.
    let conflict = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "X",
                "body": "manual",
                "template": "task"
            }))),
        )
        .await?;
    assert!(
        conflict.is_error.unwrap_or(false),
        "body + template must conflict: {}",
        first_text(&conflict)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_type_coupling_matches_cli_resolver() -> anyhow::Result<()> {
    // One shared nask-core resolver serves both transports: an explicit
    // type wins over the template name, and a type-adjacent undeclared
    // template name is a loud error naming the valid types — never a
    // silent default-type fallback.
    let root = temp_vault("issue-type-coupling");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let explicit = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Explicit wins",
                "template": "epic",
                "issue_type": "bug"
            }))),
        )
        .await?;
    assert!(
        !explicit.is_error.unwrap_or(false),
        "{}",
        first_text(&explicit)
    );
    let explicit_json = explicit.structured_content.expect("structured content");
    assert_eq!(
        explicit_json["type"], "bug",
        "explicit issue_type must win: {explicit_json}"
    );

    let adjacent = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Story",
                "template": "story"
            }))),
        )
        .await?;
    assert!(
        adjacent.is_error.unwrap_or(false),
        "story must be rejected, not silently defaulted"
    );
    let message = first_text(&adjacent);
    assert!(message.contains("story"), "{message}");
    for valid in ["bug", "epic", "feature", "sub-issue", "task"] {
        assert!(
            message.contains(valid),
            "the loud remedy must name valid type {valid}: {message}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_tool_description_has_no_third_party_names() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("tool-desc-clean"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let tool = tools
        .iter()
        .find(|tool| tool.name == "issue_create")
        .expect("issue_create tool");
    let description = tool.description.as_deref().unwrap_or_default().to_string();
    let schema = serde_json::to_value(&tool.input_schema).expect("issue_create schema");
    let template_description = schema["properties"]["template"]["description"]
        .as_str()
        .expect("template property description");
    let template_normalized = template_description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // The template argument must be described generically — no third-party
    // tool names in user-facing tool metadata.
    assert!(
        !description.contains("n\u{64} templates"),
        "issue_create description names third-party tooling: {description}"
    );
    assert!(
        description.contains("bundled"),
        "issue_create description must mention built-in templates generically: {description}"
    );
    assert!(
        description.contains("nask://guide/issues"),
        "issue_create description must point at the issues guide: {description}"
    );
    let listing = nask_core::template::builtin_issue_template_names().join(", ");
    assert!(
        template_normalized.contains(&listing),
        "issue_create template description must list every built-in issue template in registry \
         order: {template_description}"
    );
    assert!(
        template_description.contains("nask://guide/issues"),
        "issue_create template description must point at the issues guide: {template_description}"
    );
    assert!(
        template_description.contains("nask://template/issues/{name}"),
        "issue_create template description must point at side-scoped template resources: \
         {template_description}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_changes_status_and_closes() -> anyhow::Result<()> {
    let root = temp_vault("issue-update");
    enable_fsm(&root);
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Update me"}))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let version = mcp_issue_version(&client, &id).await;

    let updated = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "status": "in_progress",
                            "priority": "Medium",
                            "label": "urgent"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !updated.is_error.unwrap_or(false),
        "{}",
        first_text(&updated)
    );
    let updated_json = updated.structured_content.expect("structured content");
    assert_eq!(updated_json["status"], "in_progress");
    assert_eq!(updated_json["priority"], "Medium");
    assert_eq!(updated_json["labels"][0], "urgent");

    // New vaults default to the review-as-state FSM: walk the pipeline to
    // integrate, where close is the gated exit.
    for status in ["review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }

    let version = mcp_issue_version(&client, &id).await;

    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "close": "Fixed in review"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));
    assert_eq!(
        closed.structured_content.expect("structured content")["status"],
        "closed"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_rejects_line_break_close_reasons_without_writing() -> anyhow::Result<()> {
    let root = temp_vault("close-line-break");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let archive_path = root.join("issues/.archive/closed.jsonl");
    let mut failures = Vec::new();

    for (kind, reason) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let id = create_issue(&client, &format!("Close reason {kind}"), "body").await?;
        let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("live issue path");
        let issue_before = fs::read(&issue_path)?;
        let archive_before = fs::read(&archive_path).ok();
        let version_before = mcp_issue_version(&client, &id).await;
        let response = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                    "id": id,
                    "close": reason,
                    "expect_version": version_before,
                }))),
            )
            .await?;
        let error = first_text(&response);
        let issue_after = fs::read(&issue_path).ok();
        let archive_after = fs::read(&archive_path).ok();
        let version_after = mcp_issue_version(&client, &id).await;
        let rejected = response.is_error.unwrap_or(false) && error.contains("single line");
        let unchanged = issue_after.as_deref() == Some(issue_before.as_slice())
            && archive_after == archive_before
            && version_after == version_before;
        if !rejected || !unchanged {
            failures.push(format!(
                "{kind}: rejected={rejected}, unchanged={unchanged}, response={error:?}"
            ));
        }
    }

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    assert!(
        failures.is_empty(),
        "MCP must reject line-break close reasons without writing: {failures:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn issue_update_rejects_line_break_labels_without_writing() -> anyhow::Result<()> {
    let root = temp_vault("label-line-break");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let mut failures = Vec::new();

    for (kind, label) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let id = create_issue(&client, &format!("Label {kind}"), "body").await?;
        let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("live issue path");
        let issue_before = fs::read(&issue_path)?;
        let version_before = mcp_issue_version_tolerant(&client, &id).await;
        let response = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                    "id": id,
                    "label": [label],
                    "expect_version": version_before,
                }))),
            )
            .await?;
        let error = first_text(&response);
        let issue_after = fs::read(&issue_path).ok();
        let version_after = mcp_issue_version_tolerant(&client, &id).await;
        let rejected = response.is_error.unwrap_or(false) && error.contains("single line");
        let unchanged = issue_after.as_deref() == Some(issue_before.as_slice())
            && version_after == version_before;
        if !rejected || !unchanged {
            failures.push(format!(
                "{kind}: rejected={rejected}, unchanged={unchanged}, response={error:?}"
            ));
        }
    }

    // Remove path: a hand-written frontmatter can carry an
    // escaped-newline label; removing it must be refused, not rendered
    // into a History entry the issue cannot parse.
    let id = create_issue(&client, "Carried label", "body").await?;
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("live issue path");
    let text = fs::read_to_string(&issue_path)?.replace("labels: []", "labels:\n- \"a\\nb\"");
    fs::write(&issue_path, &text)?;
    let issue_before = fs::read(&issue_path)?;
    let version_before = mcp_issue_version(&client, &id).await;
    let response = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "remove_label": ["a\nb"],
                "expect_version": version_before,
            }))),
        )
        .await?;
    let error = first_text(&response);
    let unchanged = fs::read(&issue_path).ok().as_deref() == Some(issue_before.as_slice());
    if !response.is_error.unwrap_or(false) || !error.contains("single line") || !unchanged {
        failures.push(format!(
            "remove: rejected={}, unchanged={unchanged}, response={error:?}",
            response.is_error.unwrap_or(false)
        ));
    }

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    assert!(
        failures.is_empty(),
        "MCP must reject line-break labels without writing: {failures:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn read_commits_view_returns_commits_and_truncated_flag() -> anyhow::Result<()> {
    // A real git repo at the vault root (gix's own init API, no git
    // CLI): the issue is created first (the view resolves its target),
    // then two newest commits reference it and an older one is past the
    // max_commits cap.
    let root = nask_core::test_support::scratch_path(format!(
        "nask-mcp-issue-links-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    gix::init(&root).expect("gix init");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git").join("config"))
        .unwrap();
    writeln!(
        config,
        "[user]\n\tname = Nask Test\n\temail = test@nask.dev"
    )
    .unwrap();
    let repo = gix::open(&root).unwrap();
    let commit = |repo: &gix::Repository, message: &str| {
        let tree_id = repo.empty_tree().id;
        let id = match repo.head_id() {
            Ok(parent) => repo.commit("refs/heads/main", message, tree_id, [parent.detach()]),
            Err(_) => repo.commit(
                "refs/heads/main",
                message,
                tree_id,
                gix::commit::NO_PARENT_IDS,
            ),
        };
        id.expect("commit").detach().to_string()
    };

    let vault = Vault::init(&root, "TEST")?;
    let mut yaml = fs::read_to_string(root.join(".nask").join("nask.yaml")).unwrap();
    yaml.push_str("git_links:\n  max_commits: 2\n");
    fs::write(root.join(".nask").join("nask.yaml"), yaml).unwrap();

    let (server_handle, client) = spawn_server(vault).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Linked commits"}))),
        )
        .await?;
    let id = created.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    commit(&repo, "chore: scaffolding");
    commit(&repo, &format!("feat: {id} add parser"));
    commit(&repo, &format!("fix: {id} null handling"));

    let result = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id,
                "view": "commits"
            }))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let info = result
        .structured_content
        .expect("commits view structured content");
    assert_eq!(info["id"], id);
    assert_eq!(
        info["truncated"], true,
        "walk past max_commits must set the truncated flag: {info}"
    );
    assert_eq!(info["commits"].as_array().map(Vec::len), Some(2));
    assert!(
        info["commits"][0]["subject"]
            .as_str()
            .is_some_and(|s| s.contains(&id)),
        "commits: {info}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn read_commits_view_finds_lowercase_reference_by_canonical_id() -> anyhow::Result<()> {
    // Case-insensitive key matching (locked decision): a commit
    // referencing the issue in all-lowercase must be found by the
    // canonical-id query through the MCP surface.
    let root =
        nask_core::test_support::scratch_path(format!("nask-mcp-ci-lookup-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    gix::init(&root).expect("gix init");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git").join("config"))
        .unwrap();
    writeln!(
        config,
        "[user]\n\tname = Nask Test\n\temail = test@nask.dev"
    )
    .unwrap();
    let repo = gix::open(&root).unwrap();
    let commit = |repo: &gix::Repository, message: &str| {
        let tree_id = repo.empty_tree().id;
        let id = match repo.head_id() {
            Ok(parent) => repo.commit("refs/heads/main", message, tree_id, [parent.detach()]),
            Err(_) => repo.commit(
                "refs/heads/main",
                message,
                tree_id,
                gix::commit::NO_PARENT_IDS,
            ),
        };
        id.expect("commit").detach().to_string()
    };

    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Case-insensitive lookup"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // All-lowercase reference (the repo's own ids are lowercase base36).
    commit(
        &repo,
        &format!("fix: resolve {} edge case", id.to_lowercase()),
    );

    let result = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id,
                "view": "commits"
            }))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let info = result
        .structured_content
        .expect("commits view structured content");
    assert_eq!(info["id"], id);
    assert_eq!(
        info["commits"].as_array().map(Vec::len),
        Some(1),
        "canonical-id query must find the lowercase reference: {info}"
    );
    assert!(
        info["commits"][0]["subject"]
            .as_str()
            .is_some_and(|s| s.contains(&id.to_lowercase())),
        "commits: {info}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn read_commits_view_shared_cache_refreshes_on_head_change() -> anyhow::Result<()> {
    // The server holds one shared HEAD-oid-keyed cache: repeat queries
    // with an unchanged HEAD return the cached walk, and a new commit
    // (HEAD moves) is visible on the next call without a server
    // restart.
    let root = nask_core::test_support::scratch_path(format!(
        "nask-mcp-cache-refresh-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    gix::init(&root).expect("gix init");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git").join("config"))
        .unwrap();
    writeln!(
        config,
        "[user]\n\tname = Nask Test\n\temail = test@nask.dev"
    )
    .unwrap();
    let repo = gix::open(&root).unwrap();
    let commit = |repo: &gix::Repository, message: &str| {
        let tree_id = repo.empty_tree().id;
        let id = match repo.head_id() {
            Ok(parent) => repo.commit("refs/heads/main", message, tree_id, [parent.detach()]),
            Err(_) => repo.commit(
                "refs/heads/main",
                message,
                tree_id,
                gix::commit::NO_PARENT_IDS,
            ),
        };
        id.expect("commit").detach().to_string()
    };

    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Cache refresh target"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    commit(&repo, &format!("feat: {id} first"));

    // First query walks and caches; the second query (same HEAD) must
    // return the same cached result.
    let first = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id,
                "view": "commits"
            }))),
        )
        .await?;
    assert!(!first.is_error.unwrap_or(false), "{}", first_text(&first));
    let again = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id,
                "view": "commits"
            }))),
        )
        .await?;
    assert!(!again.is_error.unwrap_or(false), "{}", first_text(&again));
    assert_eq!(
        again.structured_content.expect("content")["commits"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "repeat query with unchanged HEAD must reuse the cached walk"
    );

    // HEAD moves: the next query must see the new commit.
    commit(&repo, &format!("fix: {id} second"));
    let after = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": id,
                "view": "commits"
            }))),
        )
        .await?;
    assert!(!after.is_error.unwrap_or(false), "{}", first_text(&after));
    let info = after.structured_content.expect("content");
    assert_eq!(
        info["commits"].as_array().map(Vec::len),
        Some(2),
        "HEAD change must re-walk: {info}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn issue_update_close_captures_linked_commits() -> anyhow::Result<()> {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-mcp-close-capture-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    gix::init(&root).expect("gix init");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(root.join(".git").join("config"))
        .unwrap();
    writeln!(
        config,
        "[user]\n\tname = Nask Test\n\temail = test@nask.dev"
    )
    .unwrap();
    let repo = gix::open(&root).unwrap();
    let commit = |repo: &gix::Repository, message: &str| {
        let tree_id = repo.empty_tree().id;
        let id = match repo.head_id() {
            Ok(parent) => repo.commit("refs/heads/main", message, tree_id, [parent.detach()]),
            Err(_) => repo.commit(
                "refs/heads/main",
                message,
                tree_id,
                gix::commit::NO_PARENT_IDS,
            ),
        };
        id.expect("commit").detach().to_string()
    };

    let vault =
        Vault::init_with_workflow(&root, "TEST", nask_core::workflow::InitWorkflow::Fsm, false)?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Capture target"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // A commit referencing the real issue id — the close flow must
    // capture it into `linked_commits` before writing.
    commit(&repo, &format!("fix(core): resolve {id} race"));

    // Walk the FSM pipeline to integrate, then close (the gated exit).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }
    let version = mcp_issue_version(&client, &id).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "close": "Shipped"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));

    // The archived record carries the captured commits (static capture
    // for archive portability).
    let archived = nask_core::archive::read_archived(&vault, &id)?.expect("archived record");
    let commits = archived
        .linked_commits
        .as_ref()
        .expect("close must capture linked_commits");
    assert_eq!(commits.len(), 1);
    assert!(commits[0].subject.contains(&format!("resolve {id} race")));
    // Hydrated render shows the field.
    let rendered = nask_core::issue::render_issue(&archived);
    assert!(rendered.contains("linked_commits:"), "render: {rendered}");

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn issue_create_rejects_empty_title() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issues-errors"), "TEST")?).await;
    let result = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "  "}))),
        )
        .await?;
    assert!(result.is_error.unwrap_or(false), "empty title must fail");
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_adds_and_removes_multiple_labels() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-labels"), "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Label round-trip"}))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Two labels in one call (list form).
    let version = mcp_issue_version(&client, &id).await;
    let added = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "label": ["ui", "bug"]
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let added_json = added.structured_content.expect("structured content");
    let labels = added_json["labels"].as_array().expect("labels array");
    let names: Vec<&str> = labels.iter().filter_map(|label| label.as_str()).collect();
    assert_eq!(names, vec!["ui", "bug"], "both labels must be added");

    // Removing one label keeps the other.
    let version = mcp_issue_version(&client, &id).await;
    let removed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "remove_label": ["ui"]
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    let removed_json = removed.structured_content.expect("structured content");
    let labels = removed_json["labels"].as_array().expect("labels array");
    let names: Vec<&str> = labels.iter().filter_map(|label| label.as_str()).collect();
    assert_eq!(names, vec!["bug"], "ui must be removed, bug kept");

    // Removing a missing label is a loud error, not a
    // silent no-op.
    let version = mcp_issue_version(&client, &id).await;
    let missing = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "remove_label": ["does-not-exist"]
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        missing.is_error.unwrap_or(false),
        "a missing label must error loudly: {}",
        first_text(&missing)
    );
    assert!(
        first_text(&missing).contains("does-not-exist"),
        "the error names the missing label: {}",
        first_text(&missing)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `issue_update` body arg replaces the full
/// `## Description` section; frontmatter fields are untouched and the
/// write is version-bound like every issue mutation.
#[tokio::test]
async fn issue_update_body_replaces_the_description_section() -> anyhow::Result<()> {
    let root = temp_vault("issue-body-replace");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Body round-trip",
                "body": "Original body paragraph.",
                "priority": "Medium",
                "label": ["keep-me"],
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    let id = created_json["id"].as_str().expect("issue id").to_string();

    let version = mcp_issue_version(&client, &id).await;
    let updated = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "body": "## Description\n\nReplacement body with a heading.\n\nSecond paragraph.",
                "allow_replace": true,
            }))),
        )
        .await?;
    assert!(
        !updated.is_error.unwrap_or(false),
        "{}",
        first_text(&updated)
    );
    let updated_json = updated.structured_content.expect("structured content");
    let version_after = updated_json["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(
        version_after, version,
        "the body set must advance the token"
    );

    // Frontmatter fields survive the edit untouched.
    assert_eq!(updated_json["priority"], "Medium", "priority untouched");
    assert_eq!(updated_json["status"], "open", "status untouched");
    let labels = updated_json["labels"].as_array().expect("labels");
    assert_eq!(labels.len(), 1, "labels untouched: {labels:?}");

    // The on-disk Description section holds the new body with exactly
    // one `## Description` heading (the caller-supplied heading is
    // normalized away — no duplicate-heading artifact).
    let text = std::fs::read_to_string(
        nask_core::issue::find_issue_path(&Vault::init(&root, "TEST")?, &id)
            .map_err(|e| anyhow::anyhow!("find issue: {e}"))?,
    )?;
    assert!(
        text.contains("## Description\n\nReplacement body with a heading.\n\nSecond paragraph."),
        "new body in the Description container: {text}"
    );
    assert_eq!(
        text.matches("## Description").count(),
        1,
        "no duplicate Description heading: {text}"
    );
    // The create body is gone.
    assert!(
        !text.contains("Original body paragraph."),
        "old body replaced: {text}"
    );

    // Clearing the body removes the Description container entirely.
    let version = mcp_issue_version(&client, &id).await;
    let cleared = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "body": "",
                "allow_replace": true,
            }))),
        )
        .await?;
    assert!(
        !cleared.is_error.unwrap_or(false),
        "{}",
        first_text(&cleared)
    );
    let text = std::fs::read_to_string(
        nask_core::issue::find_issue_path(&Vault::init(&root, "TEST")?, &id)
            .map_err(|e| anyhow::anyhow!("find issue: {e}"))?,
    )?;
    assert!(
        !text.contains("## Description"),
        "an empty body renders no Description container: {text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The whole-container `body` write refuses without the dedicated
/// `allow_replace` opt-in: the refusal names the opt-in and the
/// non-destructive alternatives, and nothing is written. `force` is the
/// close guard-rail's bypass and must not unlock the body write; with
/// the opt-in the replacement proceeds and destroys the sibling content.
#[tokio::test]
async fn issue_update_body_write_requires_allow_replace_without_writing() -> anyhow::Result<()> {
    let root = temp_vault("issue-body-opt-in");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let id = create_issue(
        &client,
        "Body opt-in guard",
        "## Context\n\nSibling content to protect.",
    )
    .await?;
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("live issue path");
    let before = fs::read(&issue_path)?;
    let version = mcp_issue_version(&client, &id).await;

    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "body": "Replacement without the opt-in.",
            }))),
        )
        .await?;
    let error = first_text(&refused);
    assert!(
        refused.is_error.unwrap_or(false),
        "the unguarded body write must be refused: {error}"
    );
    assert!(
        error.contains("allow_replace"),
        "the refusal names the opt-in: {error}"
    );
    assert!(
        error.contains("edit"),
        "the refusal names the section-scoped alternative: {error}"
    );
    assert_eq!(fs::read(&issue_path)?, before, "nothing written");
    assert_eq!(
        mcp_issue_version(&client, &id).await,
        version,
        "the token is unchanged by the refusal"
    );

    // `force` bypasses the close guard-rail only — it must not unlock
    // the body write.
    let forced = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "body": "Force must not unlock this.",
                "force": true,
            }))),
        )
        .await?;
    assert!(
        forced.is_error.unwrap_or(false),
        "force does not unlock the body write: {}",
        first_text(&forced)
    );
    assert_eq!(fs::read(&issue_path)?, before, "nothing written with force");

    // With the opt-in the replacement proceeds.
    let replaced = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "body": "Opted-in replacement.",
                "allow_replace": true,
            }))),
        )
        .await?;
    assert!(
        !replaced.is_error.unwrap_or(false),
        "the opted-in replacement proceeds: {}",
        first_text(&replaced)
    );
    let text = fs::read_to_string(&issue_path)?;
    assert!(text.contains("Opted-in replacement."), "{text}");
    assert!(
        !text.contains("Sibling content to protect."),
        "the opted-in replacement destroys the sibling section: {text}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

/// `issue_update.title` retitles the issue through the create path's
/// slug rules: the filename slug regenerates, the file moves within its
/// status directory, `## History` records `title: A -> B`, and
/// `fields: {"title": ...}` stays rejected (tracker-owned).
#[tokio::test]
async fn issue_update_title_regenerates_the_slug_and_moves_the_file() -> anyhow::Result<()> {
    let root = temp_vault("issue-title-w7");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let id = create_issue(&client, "Original Title", "Body text.").await?;
    let old_path = nask_core::issue::find_issue_path(&vault, &id)?;
    assert!(
        old_path
            .to_string_lossy()
            .ends_with(&format!("{id}-original-title.md")),
        "create derives the title slug: {old_path:?}"
    );

    let version = mcp_issue_version(&client, &id).await;
    let updated = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "title": "Retitled By Tool",
            }))),
        )
        .await?;
    assert!(
        !updated.is_error.unwrap_or(false),
        "{}",
        first_text(&updated)
    );
    let updated_json = updated.structured_content.expect("structured content");
    assert_eq!(updated_json["title"], "Retitled By Tool");

    // The file moved to the regenerated slug; the old-slug file is swept.
    let new_path = nask_core::issue::find_issue_path(&vault, &id)?;
    assert!(
        new_path
            .to_string_lossy()
            .ends_with(&format!("{id}-retitled-by-tool.md")),
        "the retitle regenerates the slug: {new_path:?}"
    );
    assert!(
        !old_path.exists(),
        "the old-slug file is swept: {old_path:?}"
    );
    let text = fs::read_to_string(&new_path)?;
    assert!(text.contains("title: \"Retitled By Tool\""), "{text}");
    assert!(
        text.contains("title: Original Title -> Retitled By Tool"),
        "history records the retitle: {text}"
    );
    assert!(text.contains("Body text."), "body untouched: {text}");

    // `fields` stays closed over the tracker-owned title.
    let version = mcp_issue_version(&client, &id).await;
    let fields_rejected = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "expect_version": version,
                "fields": {"title": "Hijack"},
            }))),
        )
        .await?;
    assert!(
        fields_rejected.is_error.unwrap_or(false),
        "fields.title must stay rejected: {}",
        first_text(&fields_rejected)
    );
    let message = first_text(&fields_rejected);
    assert!(
        message.contains("tracker-owned") || message.contains("not overridable"),
        "{message}"
    );

    // The other field path stays closed too: `edit`'s frontmatter_set is
    // doc-only, so an issue target rejects it before any field is set.
    let version = mcp_issue_version(&client, &id).await;
    let frontmatter_rejected = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": version,
                "operations": [
                    {"op": "frontmatter_set", "field": "title", "value": "Hijack"}
                ],
            }))),
        )
        .await?;
    assert!(
        frontmatter_rejected.is_error.unwrap_or(false),
        "frontmatter_set must stay closed at issue targets: {}",
        first_text(&frontmatter_rejected)
    );
    let message = first_text(&frontmatter_rejected);
    assert!(
        message.contains("frontmatter_set") && message.contains("doc-only"),
        "the rejection names the op and the doc-only exclusion: {message}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

/// The retitle records `title: A -> B` in `## History`, which the parser
/// accepts only as `- ` list items: a raw break must be refused before
/// any byte is written, so the issue stays readable and the version
/// token is unchanged.
#[tokio::test]
async fn issue_update_rejects_line_break_titles_without_writing() -> anyhow::Result<()> {
    // Each case runs in its own vault: a write that lands corrupts the
    // issue, and every later call in that vault fails on the parse error.
    let mut failures = Vec::new();

    for (kind, title) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let root = temp_vault(&format!("title-line-break-{kind}"));
        let vault = Vault::init(&root, "TEST")?;
        let (server_handle, client) = spawn_server(vault.clone()).await;

        let id = create_issue(&client, &format!("Title {kind}"), "body").await?;
        let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("live issue path");
        let issue_before = fs::read(&issue_path)?;
        let version_before = mcp_issue_version_tolerant(&client, &id).await;
        let response = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                    "id": id,
                    "title": title,
                    "expect_version": version_before,
                }))),
            )
            .await?;
        let error = first_text(&response);
        let issue_after = fs::read(&issue_path).ok();
        let version_after = mcp_issue_version_tolerant(&client, &id).await;
        let rejected = response.is_error.unwrap_or(false) && error.contains("single line");
        let unchanged = issue_after.as_deref() == Some(issue_before.as_slice())
            && version_after == version_before;
        if !rejected || !unchanged {
            failures.push(format!(
                "{kind}: rejected={rejected}, unchanged={unchanged}, response={error:?}"
            ));
        }

        teardown(server_handle, client).await;
        fs::remove_dir_all(&root).ok();
    }

    assert!(
        failures.is_empty(),
        "MCP must reject line-break titles without writing: {failures:#?}"
    );
    Ok(())
}

/// The unified `delete`/`restore` wire surface. `delete`
/// soft-deletes a doc or issue to its trash; `restore` brings it back
/// with content intact (round-trip is lossless); both return the shared
/// `DeleteRestoreResult`.
#[tokio::test]
async fn delete_and_restore_round_trip_doc_and_issue() -> anyhow::Result<()> {
    let root = temp_vault("delete-restore-round-trip");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // --- doc: delete → trash → restore (bytes identical) ---
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Trash round-trip",
                "body": "# Trash round-trip\n\nOriginal body.",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let before = std::fs::read(
        doc::read_doc(&Vault::init(&root, "TEST")?, &doc_id)
            .map_err(|e| anyhow::anyhow!("read doc: {e}"))?
            .path,
    )?;

    let doc_version = mcp_doc_version(&client, &doc_id).await;
    let deleted = client
        .call_tool(
            CallToolRequestParams::new("delete").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": doc_version,
            }))),
        )
        .await?;
    assert!(
        !deleted.is_error.unwrap_or(false),
        "{}",
        first_text(&deleted)
    );
    let del_json = deleted.structured_content.expect("delete");
    assert_eq!(del_json["id"], doc_id);
    assert_eq!(del_json["kind"], "doc");
    assert_eq!(del_json["action"], "delete");
    assert!(
        del_json["location"].as_str().unwrap().contains(".trash"),
        "doc delete lands in docs/.trash: {del_json}"
    );

    let restored = client
        .call_tool(
            CallToolRequestParams::new("restore").with_arguments(args(&json!({
                "target": doc_id,
            }))),
        )
        .await?;
    assert!(
        !restored.is_error.unwrap_or(false),
        "{}",
        first_text(&restored)
    );
    let res_json = restored.structured_content.expect("restore");
    assert_eq!(res_json["kind"], "doc");
    assert_eq!(res_json["action"], "restore");
    let after = std::fs::read(
        doc::read_doc(&Vault::init(&root, "TEST")?, &doc_id)
            .map_err(|e| anyhow::anyhow!("read restored doc: {e}"))?
            .path,
    )?;
    assert_eq!(after, before, "doc round-trip is byte-identical");

    // --- issue: delete → trash.jsonl → restore (content intact) ---
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Trash me over the wire",
                "body": "Issue body to restore.",
                "priority": "High",
            }))),
        )
        .await?;
    let issue_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let version = mcp_issue_version(&client, &issue_id).await;
    let deleted = client
        .call_tool(
            CallToolRequestParams::new("delete").with_arguments(args(&json!({
                "target": issue_id,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !deleted.is_error.unwrap_or(false),
        "{}",
        first_text(&deleted)
    );
    let del_json = deleted.structured_content.expect("delete");
    assert_eq!(del_json["kind"], "issue");
    assert_eq!(del_json["action"], "delete");
    assert!(
        del_json["location"]
            .as_str()
            .unwrap()
            .contains("trash.jsonl"),
        "issue delete compacts to trash.jsonl: {del_json}"
    );

    let restored = client
        .call_tool(
            CallToolRequestParams::new("restore").with_arguments(args(&json!({
                "target": issue_id,
            }))),
        )
        .await?;
    assert!(
        !restored.is_error.unwrap_or(false),
        "{}",
        first_text(&restored)
    );
    let res_json = restored.structured_content.expect("restore");
    assert_eq!(res_json["kind"], "issue");
    assert_eq!(res_json["action"], "restore");
    assert_eq!(res_json["id"], issue_id);

    // The issue is live, listable, and content-identical.
    let shown = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id,
                "all": true,
            }))),
        )
        .await?;
    assert!(!shown.is_error.unwrap_or(false), "{}", first_text(&shown));
    let read_json = shown.structured_content.expect("read");
    assert_eq!(read_json["id"], issue_id);
    // Frontmatter is preserved on restore: verify on disk.
    let restored_text = std::fs::read_to_string(
        nask_core::issue::find_issue_path(&Vault::init(&root, "TEST")?, &issue_id)
            .map_err(|e| anyhow::anyhow!("find issue: {e}"))?,
    )?;
    assert!(
        restored_text.contains("priority: \"High\""),
        "frontmatter preserved on restore: {restored_text}"
    );

    // Restoring a non-trashed target is a loud error (nothing to restore).
    let noop = client
        .call_tool(
            CallToolRequestParams::new("restore").with_arguments(args(&json!({
                "target": "TEST-nope-restore",
            }))),
        )
        .await?;
    assert!(
        noop.is_error.unwrap_or(false),
        "restore of a non-trashed id must error: {}",
        first_text(&noop)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `restore` tool's combined no-match rejection must carry
/// the doc-side diagnostic (the trashed-candidates listing) instead of
/// collapsing to the generic "nothing to restore" that discards the
/// resolution info the doc side produces.
#[tokio::test]
async fn restore_no_match_keeps_the_doc_side_diagnostic() -> anyhow::Result<()> {
    let root = temp_vault("restore-no-match-diagnostic");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Wire Notes",
                "body": "# Wire Notes\n\nbody",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let version = mcp_doc_version(&client, &doc_id).await;
    let deleted = client
        .call_tool(
            CallToolRequestParams::new("delete").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !deleted.is_error.unwrap_or(false),
        "{}",
        first_text(&deleted)
    );

    let noop = client
        .call_tool(
            CallToolRequestParams::new("restore").with_arguments(args(&json!({
                "target": "no-such-target",
            }))),
        )
        .await?;
    assert!(
        noop.is_error.unwrap_or(false),
        "restore of a no-match target must error"
    );
    let text = first_text(&noop);
    assert!(
        text.contains("no trashed doc or issue matches"),
        "composite names both sides: {text}"
    );
    assert!(text.contains("doc-side:"), "doc-side preserved: {text}");
    assert!(
        text.contains("wire-notes"),
        "doc-side candidate preserved: {text}"
    );
    assert!(
        !text.contains("issue not found"),
        "no misleading issue wording: {text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn elements_subtask_and_set_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault_with_actor("subtasks", "mcp-test");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Checklist me",
                "body": "## Subtasks\n\n- [ ] Fix the bug\n- [x] Ship it\n- [ ] Write docs\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": id, "view": "subtask"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let items = listed.structured_content.expect("structured content");
    let arr = items["items"].as_array().expect("subtasks array");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["index"], 1);
    assert_eq!(arr[0]["done"], false);
    assert_eq!(arr[0]["text"], "Fix the bug");
    assert_eq!(arr[1]["index"], 2);
    assert_eq!(arr[1]["done"], true);

    // issue_list reports the computed rollup (read-time, not stored).
    let rollup = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    let rollup_json = rollup.structured_content.expect("structured content");
    let summary = &rollup_json["issues"][0];
    assert_eq!(summary["subtasks"]["done"], 1);
    assert_eq!(summary["subtasks"]["total"], 3);

    // Deterministic actor for the history entry.
    let version = mcp_issue_version(&client, &id).await;
    let set = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 1, "done": true, "reason": "verified in review"}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!set.is_error.unwrap_or(false), "{}", first_text(&set));
    // The update path writes (changed): the read-back token differs
    // from the caller's input token.
    let set_json = set.structured_content.expect("structured content");
    assert_ne!(
        set_json["version"].as_str().expect("version"),
        version.as_str(),
        "a changed subtask write returns a fresh token"
    );
    // The item echo rides the elements read.
    let echo = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": id, "view": "subtask"}))),
        )
        .await?;
    let echo_json = echo.structured_content.expect("structured content");
    let echo_item = &echo_json["items"][0];
    assert_eq!(echo_item["index"], 1);
    assert_eq!(echo_item["done"], true);
    assert_eq!(echo_item["text"], "Fix the bug");

    let vault = Vault::discover(&root).expect("discover vault");
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("find issue path");
    let file = fs::read_to_string(&issue_path)?;
    assert!(
        file.contains("subtask 1 done by mcp-test — verified in review"),
        "history entry: {file}"
    );
    assert!(file.contains("- [x] Fix the bug"), "marker flipped: {file}");

    // Re-setting the same state is a no-op: nothing is written, so
    // the read-back token equals the caller's input token (the
    // retired tool's changed = false contract, derived).
    let version = mcp_issue_version(&client, &id).await;
    let again = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 1, "done": true}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!again.is_error.unwrap_or(false), "{}", first_text(&again));
    let again_json = again.structured_content.expect("structured content");
    assert_eq!(
        again_json["version"].as_str().expect("version"),
        version.as_str(),
        "a no-op toggle leaves the token unchanged"
    );

    // Un-check records `undone`.
    let version = mcp_issue_version(&client, &id).await;
    let undo = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 1, "done": false}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!undo.is_error.unwrap_or(false), "{}", first_text(&undo));
    let vault = Vault::discover(&root).expect("discover vault");
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("find issue path");
    let file = fs::read_to_string(&issue_path)?;
    assert!(file.contains("subtask 1 undone by mcp-test"), "{file}");

    // Out-of-range index and empty reason error cleanly.
    let version = mcp_issue_version(&client, &id).await;
    let oob = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 9, "done": true}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(oob.is_error.unwrap_or(false), "index 9 of 3 must fail");
    assert!(
        first_text(&oob).contains("out of range"),
        "{}",
        first_text(&oob)
    );
    let version = mcp_issue_version(&client, &id).await;
    let bad_reason = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 1, "done": true, "reason": "   "}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        bad_reason.is_error.unwrap_or(false),
        "empty reason must fail"
    );
    assert!(
        first_text(&bad_reason).contains("reason must not be empty"),
        "{}",
        first_text(&bad_reason)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_close_guard_respects_force() -> anyhow::Result<()> {
    let root = temp_vault("subtask-close");
    enable_fsm(&root);
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Guard me",
                "body": "## Subtasks\n\n- [ ] open item\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Walk the FSM pipeline to integrate, the gated close exit.
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }

    // Plain close is blocked by the unchecked subtask...
    let version = mcp_issue_version(&client, &id).await;
    let blocked = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "close": "Shipped anyway"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(blocked.is_error.unwrap_or(false), "close must be blocked");
    assert!(
        first_text(&blocked).contains("unchecked"),
        "{}",
        first_text(&blocked)
    );

    // ...and `force: true` bypasses the guard (parity with --force).
    let version = mcp_issue_version(&client, &id).await;
    let forced = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "close": "Shipped anyway",
                            "force": true
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!forced.is_error.unwrap_or(false), "{}", first_text(&forced));
    assert_eq!(
        forced.structured_content.expect("structured content")["status"],
        "closed"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_subtask_op_on_archived_issue_refreshes_structured_state() -> anyhow::Result<()>
{
    let root = temp_vault_with_actor("archived-subtask-set", "mcp-test");
    enable_fsm(&root);
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Archived checklist",
                "body": "Body.\n\n## Subtasks\n\n- [ ] one\n- [ ] two\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Check item 2 first, then walk the FSM to integrate and close with
    // force (item 1 stays unchecked — plain close is blocked).
    let version = mcp_issue_version(&client, &id).await;
    let pre = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 2, "done": true}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!pre.is_error.unwrap_or(false), "{}", first_text(&pre));
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }
    let version = mcp_issue_version(&client, &id).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "close": "Shipped",
                            "force": true
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));
    let vault = Vault::discover(&root).expect("discover vault");
    assert!(
        nask_core::issue::find_issue_path(&vault, &id).is_err(),
        "issue must stay archived (no markdown materialized)"
    );

    // Subtask op on the archived issue (the retired
    // `issue_subtask_set` capability via `issue_update`): the appended
    // JSONL record must carry the flipped body marker AND refreshed
    // structured subtask state — never a stale
    // pre-mutation done flag.
    let version = mcp_issue_version(&client, &id).await;
    let done = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 1, "done": true}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!done.is_error.unwrap_or(false), "{}", first_text(&done));
    let vault = Vault::discover(&root).expect("discover vault");
    assert!(
        nask_core::issue::find_issue_path(&vault, &id).is_err(),
        "the closed issue re-compacts: it stays archived after the toggle"
    );

    let text = fs::read_to_string(root.join("issues/.archive/closed.jsonl"))?;
    assert_eq!(text.lines().count(), 2, "corrected record appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""body":"Body.\n\n## Subtasks\n\n- [x] one\n- [x] two""#),
        "body marker flipped: {line}"
    );
    assert!(
        line.contains(r#""subtasks":[{"text":"one","done":true},{"text":"two","done":true}]"#),
        "structured subtasks must refresh with the body: {line}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The subtask op on an ARCHIVED issue mutates the archive record
/// directly — the caller-supplied version token must be validated
/// BEFORE that write, exactly like the `comments` tool's archived add
/// path. A stale token surfaces `isError` with stale +
/// re-read guidance and never appends a corrected record.
#[tokio::test]
async fn issue_update_subtask_op_on_archived_issue_rejects_stale_version() -> anyhow::Result<()> {
    let root = temp_vault_with_actor("archived-subtask-set-stale", "mcp-test");
    enable_fsm(&root);
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Archived checklist stale",
                "body": "Body.\n\n## Subtasks\n\n- [ ] one\n- [ ] two\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Check item 2, then walk the FSM to integrate and close with force
    // (item 1 stays unchecked — plain close is blocked).
    let version = mcp_issue_version(&client, &id).await;
    let pre = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 2, "done": true}
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!pre.is_error.unwrap_or(false), "{}", first_text(&pre));
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }
    let version = mcp_issue_version(&client, &id).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "close": "Shipped",
                            "force": true
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));
    let vault = Vault::discover(&root).expect("discover vault");
    assert!(
        nask_core::issue::find_issue_path(&vault, &id).is_err(),
        "issue must stay archived (no markdown materialized)"
    );
    let archive_path = root.join("issues/.archive/closed.jsonl");
    let before = fs::read_to_string(&archive_path)?;

    // Stale token on the archived issue: must fail loudly, and the
    // archive log must stay byte-identical (no corrected record).
    let stale = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "subtask": {"op": "subtask", "index": 1, "done": true}
                        ,
                "expect_version": "sha256:0000",
            }))),
        )
        .await?;
    assert!(
        stale.is_error.unwrap_or(false),
        "stale version must fail on the archived path: {}",
        first_text(&stale)
    );
    let message = first_text(&stale);
    assert!(message.contains("stale"), "stale guidance: {message}");
    assert!(message.contains("re-read"), "re-read guidance: {message}");
    assert_eq!(
        fs::read_to_string(&archive_path)?,
        before,
        "no corrected record may be appended on a stale token"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A successful apply returns the read-back-verified new
/// version — every issue/link-side mutating tool result carries a
/// `version` field equal to the token a subsequent read returns, so the
/// read→edit→read loop can continue without re-reading the body.
/// Covers `issue_update`, `issue_subtask_set`, the folded
/// related/supersedes/comment element ops, and the
/// direct-JSON archived subtask path.
#[tokio::test]
async fn issue_and_link_mutators_return_read_back_version() -> anyhow::Result<()> {
    let root = temp_vault_with_actor("issue-version-return", "mcp-test");
    enable_fsm(&root);
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Versioned issue",
                "body": "Body.\n\n## Subtasks\n\n- [ ] one\n"
            }))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let other = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Superseded issue",
            }))),
        )
        .await?
        .structured_content
        .expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let doc_id = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Versioned doc",
            }))),
        )
        .await?
        .structured_content
        .expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // issue_update (status transition, live path).
    let version = mcp_issue_version(&client, &id).await;
    let updated = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "status": "in_progress",
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !updated.is_error.unwrap_or(false),
        "{}",
        first_text(&updated)
    );
    let updated_json = updated.structured_content.expect("structured content");
    let after = mcp_issue_version(&client, &id).await;
    assert_eq!(
        updated_json["version"].as_str(),
        Some(after.as_str()),
        "issue_update must return the read-back version: {updated_json}"
    );

    // The comments add op on the issue.
    let version = mcp_issue_version(&client, &id).await;
    let comment = call_comments(
        &client,
        json!({
            "target": &id,
            "op": "add",
            "body": "version check",
            "expect_version": version,
        }),
    )
    .await?;
    assert!(
        !comment.is_error.unwrap_or(false),
        "{}",
        first_text(&comment)
    );
    let comment_json = comment.structured_content.expect("structured content");
    let after = mcp_issue_version(&client, &id).await;
    assert_eq!(
        comment_json["version"].as_str(),
        Some(after.as_str()),
        "the comment op must return the read-back version: {comment_json}"
    );

    // The subtask op (the retired `issue_subtask_set`, via
    // `issue_update`).
    let version = mcp_issue_version(&client, &id).await;
    let subtask = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "subtask": {"op": "subtask", "index": 1, "done": true},
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !subtask.is_error.unwrap_or(false),
        "{}",
        first_text(&subtask)
    );
    let subtask_json = subtask.structured_content.expect("structured content");
    let after = mcp_issue_version(&client, &id).await;
    assert_eq!(
        subtask_json["version"].as_str(),
        Some(after.as_str()),
        "issue_update's subtask op must return the read-back version: {subtask_json}"
    );

    // related_add element op on the issue.
    let version = mcp_issue_version(&client, &id).await;
    let related = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "related_add", "issue": other }]),
        false,
    )
    .await?;
    assert!(
        !related.is_error.unwrap_or(false),
        "{}",
        first_text(&related)
    );
    let related_json = related.structured_content.expect("structured content");
    let after = mcp_issue_version(&client, &id).await;
    assert_eq!(
        related_json["version"].as_str(),
        Some(after.as_str()),
        "the related op must return the read-back version: {related_json}"
    );

    // supersedes_add element op on the issue (delegated to the links seam).
    let version = mcp_issue_version(&client, &id).await;
    let supersedes = call_edit_elements(
        &client,
        &id,
        &version,
        json!([{ "op": "supersedes_add", "target": other }]),
        false,
    )
    .await?;
    assert!(
        !supersedes.is_error.unwrap_or(false),
        "{}",
        first_text(&supersedes)
    );
    let supersedes_json = supersedes.structured_content.expect("structured content");
    let after = mcp_issue_version(&client, &id).await;
    assert_eq!(
        supersedes_json["version"].as_str(),
        Some(after.as_str()),
        "the supersedes op must return the read-back version: {supersedes_json}"
    );

    // related_add / supersedes_add element ops (doc-side mirrors).
    let version = mcp_doc_version(&client, &doc_id).await;
    let doc_related = call_edit_elements(
        &client,
        &doc_id,
        &version,
        json!([{ "op": "related_add", "issue": id }]),
        false,
    )
    .await?;
    assert!(
        !doc_related.is_error.unwrap_or(false),
        "{}",
        first_text(&doc_related)
    );
    let doc_related_json = doc_related.structured_content.expect("structured content");
    let after = mcp_doc_version(&client, &doc_id).await;
    assert_eq!(
        doc_related_json["version"].as_str(),
        Some(after.as_str()),
        "the doc-side related op must return the read-back version: {doc_related_json}"
    );

    let version = mcp_doc_version(&client, &doc_id).await;
    let doc_supersedes = call_edit_elements(
        &client,
        &doc_id,
        &version,
        json!([{ "op": "supersedes_add", "target": other }]),
        false,
    )
    .await?;
    assert!(
        !doc_supersedes.is_error.unwrap_or(false),
        "{}",
        first_text(&doc_supersedes)
    );
    let doc_supersedes_json = doc_supersedes
        .structured_content
        .expect("structured content");
    let after = mcp_doc_version(&client, &doc_id).await;
    assert_eq!(
        doc_supersedes_json["version"].as_str(),
        Some(after.as_str()),
        "the doc-side supersedes op must return the read-back version: {doc_supersedes_json}"
    );

    // Archived direct-JSON path (subtask set on a closed issue): the
    // result version must match the token a read of the archived issue
    // returns after the record append.
    for status in ["review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                    "id": id,
                    "status": status,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }
    let version = mcp_issue_version(&client, &id).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "close": "Shipped",
                "force": true,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));
    let archived_set = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "subtask": {"op": "subtask", "index": 1, "done": true},
                "expect_version": "sha256:0000",
            }))),
        )
        .await?;
    assert!(
        archived_set.is_error.unwrap_or(false),
        "stale archived token must fail: {}",
        first_text(&archived_set)
    );
    let version = mcp_issue_version(&client, &id).await;
    let archived_done = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "subtask": {"op": "subtask", "index": 1, "done": true},
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !archived_done.is_error.unwrap_or(false),
        "{}",
        first_text(&archived_done)
    );
    let archived_json = archived_done
        .structured_content
        .expect("structured content");
    let after = mcp_issue_version(&client, &id).await;
    assert_eq!(
        archived_json["version"].as_str(),
        Some(after.as_str()),
        "archived subtask op via issue_update must return the read-back version: {archived_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A no-frontmatter (unimported) plain Markdown file under
/// docs/, read through the MCP `read` entry layer, lands in
/// `Target::PlainMarkdown` — id:null, no managed-section protection
/// (a user `## History` section is NOT hidden/flagged protected), no
/// hidden lines, and the display title falls back to the first body H1
/// (not the file stem). This locks in the entry-layer routing through
/// `target::resolve` so plain docs are never mislabeled `ImportedDoc`.
#[tokio::test]
async fn read_unimported_plain_markdown_is_unmanaged() -> anyhow::Result<()> {
    let root = temp_vault("plain-read-unmanaged");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A no-frontmatter doc with a user `## History` section — the exact
    // mislabeling case: if the entry layer hardcoded `ImportedDoc`, the
    // `## History` would be a managed section (hidden + protected) and
    // id would be Some("").
    fs::create_dir_all(root.join("docs"))?;
    fs::write(
        root.join("docs").join("plain2.md"),
        "# Plain\n\nBody paragraph here.\n\n## History\n\n- 2026-08-01T10:00:00Z created\n",
    )?;

    let read = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "docs/plain2.md"}))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let json = read.structured_content.expect("read");
    assert_eq!(json["target"], "plain");
    assert_eq!(
        json["id"],
        serde_json::Value::Null,
        "id:null not Some(\"\")"
    );
    assert_eq!(json["doc_type"], serde_json::Value::Null);
    assert_eq!(
        json["title"], "Plain",
        "title falls back to the first H1, not the file stem"
    );
    // All 7 lines visible, none protected (History is user content) —
    // unprotected lines omit the `protected` flag entirely.
    assert_eq!(json["lines_shown"], 7, "no hidden lines: {json}");
    for line in json["lines"].as_array().expect("lines") {
        assert!(
            line.get("protected").is_none(),
            "unprotected lines omit the flag: {line}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn tools_list_carries_annotations() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("tool-annotations"), "TEST")?).await;

    let tools = client.list_all_tools().await?;
    // The PARITY const counts the router tool surface: the unified
    // `edit` (the frontmatter quartet, the link/wikilink sextet, the 13
    // block-elements mutations, the 10 relationship mutations, and the
    // line trio), `search` (the `scope` param carries the query pair),
    // `elements` (the element view reads), `read` (the view enum
    // carries the 8-tool doc_read family), `list` (carrying `doc_list`/
    // `issue_list`, with `issue_subtask_set` absorbed into
    // `issue_update`), the generic `resource_get` lookup, the unified
    // `delete`/`restore` pair, the `issue_archive` operator verb, the
    // `reindex` maintenance verb, `config` (read) and `config_set`
    // (mutation), `doctor_fix` (the doctor repair catalogue), the
    // `vault_fmt` formatter (the porcelain verbs live in CLI_ONLY), and
    // `archive_hydrate` (the read-only archive reports live in CLI_ONLY)
    // = 23 router tools.
    assert_eq!(tools.len(), 23, "unexpected tool count: {tools:?}");

    // Every tool carries all four hints (reference-server convention), so
    // clients can gate risky calls.
    for tool in &tools {
        let annotations = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("tool {} lacks ToolAnnotations", tool.name));
        assert!(
            annotations.read_only_hint.is_some(),
            "{} missing readOnlyHint",
            tool.name
        );
        assert!(
            annotations.idempotent_hint.is_some(),
            "{} missing idempotentHint",
            tool.name
        );
        assert!(
            annotations.destructive_hint.is_some(),
            "{} missing destructiveHint",
            tool.name
        );
        assert!(
            annotations.open_world_hint.is_some(),
            "{} missing openWorldHint",
            tool.name
        );
    }

    // Read-only tools: readOnlyHint + idempotentHint.
    for name in [
        "vault_info",
        "read",
        "list",
        "search",
        "elements",
        "validate",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("tool {name} not advertised"));
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(true), "{name}");
        assert_eq!(annotations.idempotent_hint, Some(true), "{name}");
        assert_eq!(annotations.destructive_hint, Some(false), "{name}");
    }

    // Mutating tools: explicitly NOT read-only; additive (not destructive),
    // closed world, not idempotent. (The folded codeblock/details/item/
    // callout/related/supersedes/comment adds ride the `edit` union —
    // its annotations sit in the destructive group below.)
    for name in ["issue_create", "issue_update"] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("tool {name} not advertised"));
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(false), "{name}");
        assert_eq!(annotations.idempotent_hint, Some(false), "{name}");
        assert_eq!(annotations.destructive_hint, Some(false), "{name}");
        assert_eq!(annotations.open_world_hint, Some(false), "{name}");
    }

    // Destructive mutating tools: replace or delete existing content, so
    // clients must gate them (destructiveHint = true). The unified `edit`
    // tool carries the folded block-elements mutations; the
    // unified `delete` tool is destructive by design.
    for name in ["doc_create", "delete", "edit"] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("tool {name} not advertised"));
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(false), "{name}");
        assert_eq!(annotations.idempotent_hint, Some(false), "{name}");
        assert_eq!(annotations.destructive_hint, Some(true), "{name}");
        assert_eq!(annotations.open_world_hint, Some(false), "{name}");
    }

    // `doctor_fix` is the destructive-but-
    // idempotent repair face (a second run over the same state performs
    // no content writes).
    {
        let tool = tools
            .iter()
            .find(|tool| tool.name == "doctor_fix")
            .expect("doctor_fix advertised");
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(false), "doctor_fix");
        assert_eq!(annotations.idempotent_hint, Some(true), "doctor_fix");
        assert_eq!(annotations.destructive_hint, Some(true), "doctor_fix");
        assert_eq!(annotations.open_world_hint, Some(false), "doctor_fix");
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// `doctor_fix` runs the SHARED
/// doctor catalogue (the same core seam the CLI renders); a dry run plans
/// without writing ANY bytes (including the layout scaffolding), the
/// real fix repairs, and a second run is a no-op.
#[tokio::test]
async fn doctor_fix_runs_the_shared_catalogue() -> anyhow::Result<()> {
    let root = temp_vault("doctor-fix-tool");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // Full dry run on a pristine vault: the layout scaffolding is PLANNED,
    // never written.
    let dry = client
        .call_tool(
            CallToolRequestParams::new("doctor_fix")
                .with_arguments(args(&json!({"dry_run": true}))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry = dry.structured_content.expect("dry doctor_fix result");
    assert!(
        dry["repairs"]
            .as_array()
            .expect("repairs")
            .iter()
            .any(|repair| repair["action"]
                .as_str()
                .is_some_and(|action| action.contains("would create"))),
        "the layout plan is stated: {dry}"
    );
    assert!(
        !vault.issues_dir().exists(),
        "a dry run must not materialise the layout scaffolding"
    );
    assert!(
        !vault.index_dir().join("meta.json").exists(),
        "a dry run builds no index"
    );

    // The real repair run scaffolds the layout and leaves no findings.
    let result = client
        .call_tool(CallToolRequestParams::new("doctor_fix"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("doctor_fix result");
    assert_eq!(report["healthy"], true, "{report}");
    assert!(
        vault.issues_dir().join("open").join(".gitkeep").exists(),
        "the real fix scaffolds the issue layout"
    );
    for area in ["layout", "workflow", "index"] {
        assert!(
            report["repairs"]
                .as_array()
                .expect("repairs")
                .iter()
                .any(|repair| repair["area"] == area),
            "the {area} repair is reported: {report}"
        );
    }

    // Idempotency: a second real run repairs nothing (the index
    // freshness gate skips a fresh rebuild) and stays healthy.
    let second = client
        .call_tool(CallToolRequestParams::new("doctor_fix"))
        .await?;
    assert!(!second.is_error.unwrap_or(false), "{}", first_text(&second));
    let second = second.structured_content.expect("second doctor_fix result");
    assert_eq!(second["healthy"], true, "{second}");
    assert!(
        second.get("repairs").is_none(),
        "a second run repairs nothing (empty repairs omitted): {second}"
    );

    // `only` scoping stays intact: the focused run reports no other areas.
    let focused = client
        .call_tool(
            CallToolRequestParams::new("doctor_fix")
                .with_arguments(args(&json!({"only": ["index"]}))),
        )
        .await?;
    assert!(
        !focused.is_error.unwrap_or(false),
        "{}",
        first_text(&focused)
    );
    let focused = focused
        .structured_content
        .expect("focused doctor_fix result");
    assert!(
        focused["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .all(|check| check["id"] != "conformance"),
        "the focused run skips non-selected areas: {focused}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `doctor_fix` is a normal deniable mutation (not on
/// the always-enabled floor).
#[tokio::test]
async fn doctor_fix_is_deniable_by_tools_gating() -> anyhow::Result<()> {
    let root = temp_vault("doctor-fix-gating");
    let vault = Vault::init(&root, "TEST")?;
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(
        &nask_yaml,
        format!("{existing}tools:\n  deny: [doctor_fix]\n"),
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        !names.contains(&"doctor_fix"),
        "doctor_fix is deniable: {names:?}"
    );
    assert!(
        names.contains(&"validate") && names.contains(&"vault_info"),
        "the recovery floor stays served: {names:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn search_rejects_bogus_status_quietly() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("query-status"), "TEST")?).await;

    // `status:bogus` is a valid DSL query that matches nothing (exit 0
    // with empty result), not an error. Unknown status values are
    // silently treated as non-matching filters (DSL era).
    // Exercised through the `search` tool's
    // docs scope (the retired `doc_query`'s semantics).
    let result = client
        .call_tool(
            CallToolRequestParams::new("search").with_arguments(args(&json!({
                "query": "status:bogus x",
                "scope": "docs"
            }))),
        )
        .await?;
    // No error: bogus status just produces no matches.
    assert!(
        !result.is_error.unwrap_or(false),
        "bogus status must not error (DSL era), got: {}",
        first_text(&result)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn validate_reports_clean_vault() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("validate-clean"), "TEST")?).await;
    let result = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    assert_eq!(report["validated"], 0);
    assert!(
        report.get("violations").is_none(),
        "empty violations are omitted: {report}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn validate_reports_schema_violations() -> anyhow::Result<()> {
    let root = temp_vault("validate-dirty");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // An `adr` without the mandatory `status` field.
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "bad-adr"),
        "---\ntype: adr\ntitle: Missing Status\n---\n\n# Missing Status\n",
    )?;

    let result = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    assert_eq!(report["validated"], 1);
    let violations = report["violations"].as_array().expect("violations array");
    assert_eq!(violations.len(), 1);
    let message = violations[0].as_str().expect("violation message");
    assert!(
        message.contains("missing mandatory field: status"),
        "{message}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn validate_scopes_paths_and_prunes_clean_files() -> anyhow::Result<()> {
    // `paths` scopes both phases (mirroring `nask lint
    // [paths]`), `findings_only` prunes clean-file reports — the cheap
    // "no findings for target X" check.
    let root = temp_vault("validate-scoped");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir().join("knowledge"))?;
    fs::write(
        vault.docs_dir().join("knowledge/good.md"),
        "---\ntype: doc\ntitle: Good\n---\n\n# Good\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[good]]\n",
    )?;
    fs::write(
        vault.docs_dir().join("knowledge/linty.md"),
        "---\ntype: doc\ntitle: Linty\n---\n\n# Linty\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- Related docs: [gone](docs/gone.md)\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    // Scoped to the linty file with pruning: one checked file, one
    // non-clean report.
    let result = client
        .call_tool(CallToolRequestParams::new("validate").with_arguments(args(
            &json!({"paths": ["docs/knowledge/linty.md"], "findings_only": true}),
        )))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    assert_eq!(report["validated"], 1, "{report:?}");
    assert!(
        report.get("violations").is_none(),
        "empty violations are omitted: {report}"
    );
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:?}");
    assert!(findings[0]["path"].as_str().unwrap().contains("linty.md"));

    // Scoped to the clean file with pruning: an empty findings array is
    // the cheap "no findings for target X" answer.
    let result = client
        .call_tool(CallToolRequestParams::new("validate").with_arguments(args(
            &json!({"paths": ["docs/knowledge/good.md"], "findings_only": true}),
        )))
        .await?;
    let report = result.structured_content.expect("structured content");
    assert_eq!(report["validated"], 1, "{report:?}");
    assert!(
        report.get("findings").is_none(),
        "empty findings are omitted: {report:?}"
    );

    // A missing path is a loud domain rejection (isError + envelope).
    let result = client
        .call_tool(
            CallToolRequestParams::new("validate")
                .with_arguments(args(&json!({"paths": ["docs/nope.md"]}))),
        )
        .await?;
    assert!(
        result.is_error.unwrap_or(false),
        "missing path must be isError: {}",
        first_text(&result)
    );
    assert!(
        first_text(&result).contains("path not found"),
        "{}",
        first_text(&result)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_create_bounds_the_warning_payload_at_the_cap() -> anyhow::Result<()> {
    // The payload's `warnings` array caps at 20 with
    // `warnings_count` (pre-truncation total) and `warnings_truncated`
    // as the companions; an untouched list carries neither companion.
    let root = temp_vault("doc-create-warning-cap");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // 25 trailing-space lines: one MD009 finding each (plus whatever the
    // template's sections contribute on top).
    let mut body = String::from("# Capped\n\n## Summary\n\n");
    for index in 0..25 {
        let _ = writeln!(body, "line {index} with a trailing space ");
    }
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Capped",
                "body": body
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let payload = created.structured_content.expect("structured content");
    let warnings = payload["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings.len(), 20, "the sample caps at 20: {payload:?}");
    assert!(
        payload["warnings_count"]
            .as_u64()
            .is_some_and(|count| count >= 25),
        "the whole-set count is stated: {payload:?}"
    );
    assert_eq!(payload["warnings_truncated"], true, "{payload:?}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn validate_unscoped_default_is_a_capped_summary() -> anyhow::Result<()> {
    // The whole-vault default is a summary — the
    // `findings_count` of the whole set plus at most 20 sample reports,
    // with `findings_truncated` as the marker; a scoped call stays the
    // uncapped canonical report.
    let root = temp_vault("validate-sample-cap");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    // 25 docs with a missing required section each (one non-clean report
    // per file).
    for index in 0..25 {
        fs::write(
            vault.docs_dir().join(format!("sample-{index}.md")),
            format!(
                "---\ntype: doc\ntitle: Sample {index}\n---\n\n# Sample {index}\n\n## Context\n\nc\n"
            ),
        )?;
    }
    let (server_handle, client) = spawn_server(vault).await;

    // Unscoped: the summary + the capped sample.
    let result = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    assert_eq!(report["validated"], 25, "{report:?}");
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 20, "the sample caps at 20: {report:?}");
    assert_eq!(report["findings_count"], 25, "{report:?}");
    assert_eq!(report["findings_truncated"], true, "{report:?}");

    // Scoped: every row, no sample companions.
    let result = client
        .call_tool(
            CallToolRequestParams::new("validate")
                .with_arguments(args(&json!({"paths": ["docs/sample-0.md"]}))),
        )
        .await?;
    let report = result.structured_content.expect("structured content");
    assert_eq!(report["validated"], 1, "{report:?}");
    assert_eq!(
        report["findings"].as_array().map(Vec::len),
        Some(1),
        "{report:?}"
    );
    assert!(
        report.get("findings_count").is_none(),
        "the scoped call omits the sample companions: {report:?}"
    );
    assert!(
        report.get("findings_truncated").is_none(),
        "the scoped call omits the sample companions: {report:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn vault_info_reports_blocks_mode() -> anyhow::Result<()> {
    let root = temp_vault("vault-info-blocks-mode");
    // The vault's nask.yaml gains `lint.blocks: strict` (appended, so the
    // prefix/status config from init survives).
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(&nask_yaml, format!("{existing}lint:\n  blocks: strict\n"))?;
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let info = result.structured_content.expect("structured content");
    assert_eq!(info["blocks_mode"], "strict");

    // An unknown lint.blocks value is a loud tool error (isError), not a
    // silent fallback.
    fs::write(&nask_yaml, format!("{existing}lint:\n  blocks: wat\n"))?;
    let (server_handle2, client2) = spawn_server(Vault::discover(&root)?).await;
    let result = client2
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(
        result.is_error.unwrap_or(false),
        "unknown lint.blocks must be a loud error: {}",
        first_text(&result)
    );
    assert!(
        first_text(&result).contains("unknown lint.blocks value"),
        "{}",
        first_text(&result)
    );

    teardown(server_handle, client).await;
    teardown(server_handle2, client2).await;
    Ok(())
}

#[tokio::test]
async fn validate_reports_strict_block_findings() -> anyhow::Result<()> {
    let root = temp_vault("validate-strict-blocks");
    let vault = Vault::init(&root, "TEST")?;
    // Strict mode: the official parsers run inside validate's lint pass.
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(&nask_yaml, format!("{existing}lint:\n  blocks: strict\n"))?;
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(
        doc_path(&vault.root, "blocks"),
        "---\ntype: doc\ntitle: Blocks\n---\n\n# Blocks\n\n```mermaid\ngraph TD\nA --> B -->\n```\n\n```katex\n\\frac{a}{b\n```\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    let files = report["findings"].as_array().expect("findings array");
    let blocks = files[0]["blocks"].as_array().expect("blocks array");
    assert_eq!(blocks.len(), 2, "both render-language blocks reported");

    let mermaid = &blocks[0];
    assert_eq!(mermaid["pass"], false);
    let diagnostics = mermaid["diagnostics"].as_array().expect("diagnostics");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["rule"], "merman.parse.diagram_parse");
    assert_eq!(diagnostics[0]["severity"], "Error");
    assert_eq!(
        diagnostics[0]["line"], 10,
        "content line 2 past the fence at 8"
    );
    assert_eq!(diagnostics[0]["column"], 12);

    let katex = &blocks[1];
    assert_eq!(katex["pass"], false);
    let diagnostics = katex["diagnostics"].as_array().expect("diagnostics");
    assert_eq!(diagnostics[0]["rule"], "katex.parse");
    assert_eq!(diagnostics[0]["severity"], "Error");
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .expect("message")
            .contains("KaTeX parse error")
    );

    teardown(server_handle, client).await;
    Ok(())
}

// The system-instruction payload rides BOTH protocol eras
// and carries the locked front-door content — never the tool-inventory
// enumeration the harness already provides.
#[tokio::test]
async fn instructions_carry_locked_directives_on_initialize_and_discover() -> anyhow::Result<()> {
    let expected = nask_core::resources::INSTRUCTIONS.trim();
    // 1,192 CHARACTERS (the locked front-door payload inside the
    // recorded 1,200-char budget; the size pin catches text drift).
    assert_eq!(
        expected.chars().count(),
        1192,
        "the locked 1,192-char front-door payload"
    );
    for fragment in [
        "closes from in_progress only",
        "follow the template exactly",
        "Never hand-edit frontmatter or links",
        "unique substring",
        "call validate",
        "nask://guide",
        "Work in order",
        "Prompts are user-invoked guidance only",
        "refused close names allowed targets",
        "Token economy",
        "doctor_fix",
    ] {
        assert!(
            expected.contains(fragment),
            "the instructions must carry the directive {fragment:?}:\n{expected}"
        );
    }
    assert!(
        !expected.contains("nask vault doctor fix"),
        "the instructions must not route MCP clients through the CLI:\n{expected}"
    );

    // Initialize era (the default lifecycle handshake).
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("instructions-init"), "TEST")?).await;
    let info = client
        .peer_info()
        .expect("the initialize handshake carries the server info");
    assert_eq!(
        info.instructions.as_deref(),
        Some(expected),
        "initialize-era instructions must be the locked directive text verbatim"
    );
    teardown(server_handle, client).await;

    // Discover era (server/discover, the 2026-07-28 path).
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server_handle = tokio::spawn(async move {
        let server =
            NaskServer::with_vault(Vault::init(&temp_vault("instructions-disc"), "TEST")?)?;
        server.serve(server_transport).await?.waiting().await?;
        anyhow::Ok(())
    });
    let discover_client = TestClient
        .serve_with_lifecycle(
            client_transport,
            rmcp::service::ClientLifecycleMode::Discover {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("discover-era client should connect");
    let info = discover_client
        .peer_info()
        .expect("the discover handshake carries the server info");
    assert_eq!(
        info.instructions.as_deref(),
        Some(expected),
        "discover-era instructions must be the locked directive text verbatim"
    );
    // A discover request is a bootstrap probe: the server remains open to
    // either lifecycle until a real request carrying per-request metadata
    // commits it. Drive one before cancelling — a cancel straight after the
    // probe closes the transport mid-handshake, which is not a served
    // disconnect and has no clean server exit.
    let listed = discover_client.list_resources(None).await?;
    assert!(
        !listed.resources.is_empty(),
        "the committed discover-era server serves its resources"
    );
    discover_client
        .cancel()
        .await
        .expect("discover client cancels");
    server_handle
        .await
        .expect("discover server joins")
        .expect("discover server exits cleanly");
    Ok(())
}

#[tokio::test]
async fn resources_listed_and_readable() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("resources"), "TEST")?).await;

    // Static resources.
    let guide = client
        .read_resource(ReadResourceRequestParams::new("nask://guide"))
        .await?;
    let guide_text = match &guide.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert!(guide_text.contains("Nask"), "{guide_text}");
    // The guide is the core-owned bundled resource, served verbatim.
    assert_eq!(guide_text, nask_core::resources::VAULT_GUIDE);

    let schema = client
        .read_resource(ReadResourceRequestParams::new("nask://schema"))
        .await?;
    let schema_text = match &schema.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert!(schema_text.contains("doc_types:"), "{schema_text}");

    // The query-dsl grammar reference is a static resource (mechanics
    // moved out of tool descriptions).
    let dsl = client
        .read_resource(ReadResourceRequestParams::new("nask://reference/query-dsl"))
        .await?;
    let dsl_text = match &dsl.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    // Served verbatim from the bundled guide.
    assert_eq!(dsl_text, nask_core::resources::QUERY_DSL);
    // The grammar reference covers the DSL's core mechanics (static
    // reference, nothing parameterized).
    for fragment in ["field:value", "OR", "NOT", "scope"] {
        assert!(dsl_text.contains(fragment), "query-dsl grammar: {fragment}");
    }

    // The doc-type manifest reference is a static
    // resource (the query-dsl precedent), served verbatim.
    let doc_types = client
        .read_resource(ReadResourceRequestParams::new("nask://reference/doc-types"))
        .await?;
    let doc_types_text = match &doc_types.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert_eq!(doc_types_text, nask_core::resources::DOC_TYPES);
    for fragment in ["doc type", "doc_types:", "nask://schema", "research-note"] {
        assert!(
            doc_types_text.contains(fragment),
            "doc-types reference: {fragment}"
        );
    }

    // The default test client negotiates 2025-11-25: the caching
    // hints are OMITTED entirely below 2026-07-28 (fields None, never
    // 0) — the dedicated 2026-07-28 test asserts the hint values.
    assert_eq!(guide.ttl_ms, None);
    assert_eq!(schema.ttl_ms, None);
    assert_eq!(dsl.ttl_ms, None);
    assert_eq!(doc_types.ttl_ms, None);

    // Templates are advertised per side and readable, rendered with an
    // empty context.
    let templates = client.list_all_resource_templates().await?;
    assert_eq!(templates.len(), 2);
    assert_eq!(templates[0].uri_template, "nask://template/docs/{name}");
    assert_eq!(templates[0].name, "Doc template");
    assert_eq!(
        templates[0].description.as_deref(),
        Some("A built-in or user doc-side template, rendered with an empty context.")
    );
    assert_eq!(templates[1].uri_template, "nask://template/issues/{name}");
    assert_eq!(templates[1].name, "Issue template");
    assert_eq!(
        templates[1].description.as_deref(),
        Some("A built-in or user issue-side template, rendered with an empty context.")
    );

    let adr = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/adr"))
        .await?;
    let adr_text = match &adr.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert!(adr_text.contains("### Context"), "{adr_text}");
    // A bundled doc template is a concrete resource too.
    let runbook = client
        .read_resource(ReadResourceRequestParams::new(
            "nask://template/docs/runbook",
        ))
        .await?;
    let runbook_text = match &runbook.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert!(
        runbook_text.contains("## Symptoms and signals"),
        "{runbook_text}"
    );
    // Issue-side templates are concrete resources too.
    let epic = client
        .read_resource(ReadResourceRequestParams::new(
            "nask://template/issues/epic",
        ))
        .await?;
    let epic_text = match &epic.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert!(epic_text.contains("### Definition of Done"), "{epic_text}");

    // An unknown name on a valid side is a protocol-level error, not a
    // tool error.
    let missing = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/nope"))
        .await;
    assert!(matches!(missing, Err(ServiceError::McpError(_))));

    teardown(server_handle, client).await;
    Ok(())
}

/// Per the 2026-07-28 caching spec (SEP-2549): all three
/// resource methods carry ttlMs + cacheScope — the listings and
/// vault-derived reads brief/private, the static references long/public.
#[tokio::test]
async fn resource_results_carry_ttl_and_cache_scope() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("resource-ttl"), "TEST")?;
    // Negotiate 2026-07-28: the hints only ride that negotiation
    // (the same gate `list_tools` applies). rmcp 3.2.0 refuses to
    // negotiate 2026-07-28 over `initialize`, so the pair is wired
    // directly at that version (`spawn_server_2026`).
    let (server_handle, client) = spawn_server_2026(vault);

    // The pre-2026-07-28 default negotiation omits the hints entirely
    // (the fields stay None, never 0) — regression guard for the gate.

    // resources/list: vault-derived → 60_000 ms / private.
    let listed = client.list_resources(None).await?;
    assert_eq!(listed.ttl_ms, Some(60_000), "{:?}", listed.ttl_ms);
    assert_eq!(
        listed.cache_scope,
        Some(rmcp::model::CacheScope::Private),
        "{:?}",
        listed.cache_scope
    );

    // resources/templates/list: vault-derived → 60_000 ms / private.
    let templates = client.list_resource_templates(None).await?;
    assert_eq!(templates.ttl_ms, Some(60_000), "{:?}", templates.ttl_ms);
    assert_eq!(
        templates.cache_scope,
        Some(rmcp::model::CacheScope::Private),
        "{:?}",
        templates.cache_scope
    );

    // resources/read: static (doc-types) → 300_000 ms / public;
    // vault-derived (schema) → 60_000 ms / private.
    let static_read = client
        .read_resource(ReadResourceRequestParams::new("nask://reference/doc-types"))
        .await?;
    assert_eq!(
        static_read.ttl_ms,
        Some(300_000),
        "{:?}",
        static_read.ttl_ms
    );
    assert_eq!(
        static_read.cache_scope,
        Some(rmcp::model::CacheScope::Public),
        "{:?}",
        static_read.cache_scope
    );
    for uri in [
        "nask://guide",
        "nask://reference/op",
        "nask://reference/query-dsl",
    ] {
        let static_read = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await?;
        assert_eq!(static_read.ttl_ms, Some(300_000), "{uri}");
        assert_eq!(
            static_read.cache_scope,
            Some(rmcp::model::CacheScope::Public),
            "{uri}"
        );
    }
    let derived_read = client
        .read_resource(ReadResourceRequestParams::new("nask://schema"))
        .await?;
    assert_eq!(
        derived_read.ttl_ms,
        Some(60_000),
        "{:?}",
        derived_read.ttl_ms
    );
    assert_eq!(
        derived_read.cache_scope,
        Some(rmcp::model::CacheScope::Private),
        "{:?}",
        derived_read.cache_scope
    );

    drop(client.cancel().await);
    let _ = server_handle.await;
    let _ = std::fs::remove_dir_all(nask_core::test_support::scratch_path(
        "nask-mcp-resource-ttl",
    ));
    Ok(())
}

/// The 2026-07-28 caching hints must ride the
/// REAL discover ingress — not only the `serve_directly` simulated peer
/// of `spawn_server_2026`. The instructions test proves the discover
/// roundtrip but reads only `peer_info()` (from `get_info()`); this arm
/// discriminates the per-request RESULT: the discover-era client's
/// request `_meta` must feed `RequestContext::protocol_version()` so the
/// server's `supports_cache_hints` gate (server.rs:272) rides — proven by
/// `ttl_ms == Some(60_000)` / scope private appearing end-to-end. That
/// per-request ingress proof is covered by no other test in the suite.
#[tokio::test]
async fn resource_hints_ride_discover_ingress() -> anyhow::Result<()> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server_handle = tokio::spawn(async move {
        let server =
            NaskServer::with_vault(Vault::init(&temp_vault("resource-ttl-disc"), "TEST")?)?;
        server.serve(server_transport).await?.waiting().await?;
        anyhow::Ok(())
    });
    // The exact discover pattern of the instructions test.
    let client = TestClient
        .serve_with_lifecycle(
            client_transport,
            rmcp::service::ClientLifecycleMode::Discover {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("discover-era client should connect");

    // resources/list: vault-derived → 60_000 ms / private.
    let listed = client.list_resources(None).await?;
    assert_eq!(listed.ttl_ms, Some(60_000), "{:?}", listed.ttl_ms);
    assert_eq!(
        listed.cache_scope,
        Some(rmcp::model::CacheScope::Private),
        "{:?}",
        listed.cache_scope
    );
    // resources/read: static → 300_000 ms / public.
    let static_read = client
        .read_resource(ReadResourceRequestParams::new("nask://reference/doc-types"))
        .await?;
    assert_eq!(
        static_read.ttl_ms,
        Some(300_000),
        "{:?}",
        static_read.ttl_ms
    );
    assert_eq!(
        static_read.cache_scope,
        Some(rmcp::model::CacheScope::Public),
        "{:?}",
        static_read.cache_scope
    );

    drop(client.cancel().await);
    let _ = server_handle.await;
    let _ = std::fs::remove_dir_all(nask_core::test_support::scratch_path(
        "nask-mcp-resource-ttl-disc",
    ));
    Ok(())
}

/// The pre-2026-07-28 negotiation (the rmcp default client speaks
/// 2025-11-25) omits the caching hints entirely — the fields stay
/// `None`, never `0` (the `list_tools` gate generalized to resources).
#[tokio::test]
async fn resource_hints_omitted_below_2026_07_28() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("resource-ttl-old"), "TEST")?).await;

    let listed = client.list_resources(None).await?;
    assert_eq!(listed.ttl_ms, None, "{:?}", listed.ttl_ms);
    assert_eq!(listed.cache_scope, None);
    let read = client
        .read_resource(ReadResourceRequestParams::new("nask://reference/doc-types"))
        .await?;
    assert_eq!(read.ttl_ms, None, "{:?}", read.ttl_ms);
    assert_eq!(read.cache_scope, None);

    teardown(server_handle, client).await;
    Ok(())
}

/// Listing entries carry the
/// discovery metadata the spec defines — a display `title`, the
/// `text/markdown` MIME type, and audience/priority annotations derived
/// from the page registry (audience) and its ascending order key
/// (priority, scaled into the protocol's `0.0..=1.0` range). A tree or
/// list UI reads these instead of bare `uri`/`name`/`description`.
#[tokio::test]
async fn listing_entries_carry_title_mime_type_and_annotations() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("resource-enriched"), "TEST")?).await;

    let listed = client.list_resources(None).await?;
    let find = |uri: &str| {
        listed
            .resources
            .iter()
            .find(|resource| resource.uri == uri)
            .unwrap_or_else(|| panic!("{uri} is listed: {:?}", listed.resources.len()))
    };

    // The index page is both-audience, markdown, and top of the order.
    let guide = find("nask://guide");
    assert_eq!(
        guide.title.as_deref(),
        Some(guide.name.as_str()),
        "{guide:?}"
    );
    assert_eq!(
        guide.mime_type.as_deref(),
        Some("text/markdown"),
        "{guide:?}"
    );
    let annotations = guide.annotations.as_ref().expect("annotations");
    assert_eq!(
        annotations.audience.as_deref(),
        Some([rmcp::model::Role::User, rmcp::model::Role::Assistant].as_slice()),
        "{guide:?}"
    );
    let index_priority = annotations.priority.expect("a scaled priority");
    assert!((0.0..=1.0).contains(&index_priority), "{index_priority}");

    // The agent-first page narrows to the assistant role; a later page
    // ranks below the index (the registry order key drives both).
    let agents = find("nask://guide/agents");
    assert_eq!(
        agents
            .annotations
            .as_ref()
            .expect("annotations")
            .audience
            .as_deref(),
        Some([rmcp::model::Role::Assistant].as_slice()),
        "{agents:?}"
    );
    let issues = find("nask://guide/issues");
    assert!(
        issues.annotations.as_ref().unwrap().priority.unwrap() < index_priority,
        "the later page ranks below the index"
    );

    // Templates are side-scoped markdown with side titles and no protocol
    // annotations.
    let doc_template = find("nask://template/docs/adr");
    assert_eq!(doc_template.name, "Doc template: adr");
    assert_eq!(
        doc_template.title.as_deref(),
        Some("Doc template: adr"),
        "{doc_template:?}"
    );
    assert_eq!(
        doc_template.description.as_deref(),
        Some("A built-in or user doc-side template, rendered with an empty context.")
    );
    assert_eq!(
        doc_template.mime_type.as_deref(),
        Some("text/markdown"),
        "{doc_template:?}"
    );
    assert!(doc_template.annotations.is_none(), "{doc_template:?}");
    let issue_template = find("nask://template/issues/epic");
    assert_eq!(issue_template.name, "Issue template: epic");
    assert_eq!(
        issue_template.title.as_deref(),
        Some("Issue template: epic"),
        "{issue_template:?}"
    );
    assert_eq!(
        issue_template.description.as_deref(),
        Some("A built-in or user issue-side template, rendered with an empty context.")
    );
    assert_eq!(
        issue_template.mime_type.as_deref(),
        Some("text/markdown"),
        "{issue_template:?}"
    );
    assert!(issue_template.annotations.is_none(), "{issue_template:?}");
    assert_eq!(
        find("nask://schema").mime_type.as_deref(),
        Some("application/yaml")
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The declared `completions`
/// capability answers `ref/resource` requests — each advertised template
/// reference completes its `name` variable with that side's live
/// template names, and any other `nask://` reference completes against
/// the served resource URIs (page names included). Values are
/// prefix-filtered by the partial input and capped at the protocol's
/// 100-value maximum.
#[tokio::test]
async fn completions_serve_template_and_page_names() -> anyhow::Result<()> {
    let root = temp_vault("completions");
    let vault = Vault::init(&root, "TEST")?;
    // User shadows on both sides make template-name completion vault-aware.
    fs::create_dir_all(root.join(".nask/templates/docs/custom"))?;
    fs::write(
        root.join(".nask/templates/docs/custom/custom.md"),
        "# {{ title }}\n",
    )?;
    fs::create_dir_all(root.join(".nask/templates/issues"))?;
    fs::write(
        root.join(".nask/templates/issues/epic.md"),
        "# {{ title }}\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    // The capability rides the negotiated server config.
    let capabilities = client
        .peer_info()
        .expect("the initialize result is retained")
        .capabilities
        .clone();
    assert!(
        capabilities.completions.is_some(),
        "the server declares completions: {capabilities:?}"
    );

    // 1) Each advertised template variable completes to its own side's names.
    let docs = client
        .peer()
        .complete_resource_argument("nask://template/docs/{name}", "name", "", None)
        .await?;
    assert!(docs.values.contains(&"custom".to_string()), "{docs:?}");
    assert!(docs.values.contains(&"adr".to_string()), "{docs:?}");
    assert!(!docs.values.contains(&"task".to_string()), "{docs:?}");
    assert!(!docs.values.contains(&"epic".to_string()), "{docs:?}");
    assert!(docs.values.len() <= 100, "{docs:?}");
    assert_eq!(docs.has_more, Some(false), "{docs:?}");

    let issues = client
        .peer()
        .complete_resource_argument("nask://template/issues/{name}", "name", "", None)
        .await?;
    assert!(issues.values.contains(&"epic".to_string()), "{issues:?}");
    assert!(issues.values.contains(&"bug".to_string()), "{issues:?}");
    assert!(!issues.values.contains(&"custom".to_string()), "{issues:?}");
    assert!(!issues.values.contains(&"adr".to_string()), "{issues:?}");
    assert!(issues.values.len() <= 100, "{issues:?}");
    assert_eq!(issues.has_more, Some(false), "{issues:?}");

    // 2) The client's typed prefix filters the set.
    let filtered = client
        .peer()
        .complete_resource_argument("nask://template/docs/{name}", "name", "cu", None)
        .await?;
    assert_eq!(filtered.values, vec!["custom".to_string()], "{filtered:?}");
    let filtered_issues = client
        .peer()
        .complete_resource_argument("nask://template/issues/{name}", "name", "ep", None)
        .await?;
    assert_eq!(
        filtered_issues.values,
        vec!["epic".to_string()],
        "{filtered_issues:?}"
    );

    // 3) Retired, unknown-side, and wrong-argument template references
    // complete to nothing.
    for (uri_template, argument) in [
        ("nask://template/{name}", "name"),
        ("nask://template/foo/{name}", "name"),
        ("nask://template/docs/{name}", "other"),
        ("nask://template/{name}", "uri"),
    ] {
        let empty = client
            .peer()
            .complete_resource_argument(uri_template, argument, "", None)
            .await?;
        assert!(
            empty.values.is_empty(),
            "{uri_template}/{argument} must complete to nothing: {empty:?}"
        );
    }

    // 4) Page names complete against the served URIs.
    let pages = client
        .peer()
        .complete_resource_argument("nask://", "uri", "nask://guide/", None)
        .await?;
    assert!(
        pages
            .values
            .iter()
            .any(|value| value == "nask://guide/issues"),
        "{pages:?}"
    );
    assert!(
        pages
            .values
            .iter()
            .all(|value| value.starts_with("nask://guide/")),
        "{pages:?}"
    );
    let template_uris = client
        .peer()
        .complete_resource_argument("nask://", "uri", "nask://template/", None)
        .await?;
    assert!(
        template_uris
            .values
            .contains(&"nask://template/docs/adr".to_string()),
        "{template_uris:?}"
    );
    assert!(
        template_uris
            .values
            .contains(&"nask://template/issues/epic".to_string()),
        "{template_uris:?}"
    );
    assert!(
        template_uris
            .values
            .iter()
            .all(|value| value.starts_with("nask://template/docs/")
                || value.starts_with("nask://template/issues/")),
        "{template_uris:?}"
    );

    // 5) A prompt reference carries no resource suggestions.
    let prompts = client
        .peer()
        .complete_prompt_argument("vault_guide", "name", "", None)
        .await?;
    assert!(prompts.values.is_empty(), "{prompts:?}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn resources_list_includes_every_template() -> anyhow::Result<()> {
    let root = temp_vault("resource-list");
    let vault = Vault::init(&root, "TEST")?;
    // User templates are discoverable from the side-split layout:
    // doc-side shadows at docs/<name>/<name>.md,
    // issue-side templates at issues/<name>.md.
    fs::create_dir_all(root.join(".nask/templates/docs/custom")).unwrap();
    fs::write(
        root.join(".nask/templates/docs/custom/custom.md"),
        "# {{ title }}\n",
    )?;
    fs::create_dir_all(root.join(".nask/templates/issues")).unwrap();
    fs::write(
        root.join(".nask/templates/issues/epic.md"),
        "# {{ title }}\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let resources = client.list_all_resources().await?;
    let uris: Vec<String> = resources
        .iter()
        .map(|resource| resource.uri.clone())
        .collect();
    assert!(uris.contains(&"nask://guide".to_string()), "{uris:?}");
    assert!(uris.contains(&"nask://schema".to_string()), "{uris:?}");
    // The query-dsl grammar reference is listed.
    assert!(
        uris.contains(&"nask://reference/query-dsl".to_string()),
        "{uris:?}"
    );
    // The doc-type manifest reference is listed.
    assert!(
        uris.contains(&"nask://reference/doc-types".to_string()),
        "{uris:?}"
    );

    // Every built-in template — nask core types plus the bundled
    // doc set and the issue set — is advertised under its side.
    for (name, _) in nask_core::template::BUILTIN_TEMPLATES {
        let uri = format!("nask://template/docs/{name}");
        assert!(uris.contains(&uri), "missing template {name}: {uris:?}");
    }
    // Issue templates (hierarchy set + kept templates).
    for (name, _) in nask_core::template::BUILTIN_ISSUE_TEMPLATES {
        let uri = format!("nask://template/issues/{name}");
        assert!(
            uris.contains(&uri),
            "missing issue template {name}: {uris:?}"
        );
    }
    // User templates from both split dirs are listed under their sides.
    assert!(
        uris.contains(&"nask://template/docs/custom".to_string()),
        "user doc template missing: {uris:?}"
    );
    assert!(
        uris.contains(&"nask://template/issues/epic".to_string()),
        "user issue template missing: {uris:?}"
    );
    // A legacy flat `.nask/templates/*.md` file is NOT advertised (the
    // split hard break — doctor --fix normalizes it).
    fs::write(root.join(".nask/templates/flat.md"), "# flat\n")?;
    let resources = client.list_all_resources().await?;
    let uris: Vec<String> = resources
        .iter()
        .map(|resource| resource.uri.clone())
        .collect();
    for uri in [
        "nask://template/flat",
        "nask://template/docs/flat",
        "nask://template/issues/flat",
    ] {
        assert!(
            !uris.contains(&uri.to_string()),
            "flat template must not be listed as {uri}: {uris:?}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn colliding_template_names_serve_and_list_per_side() -> anyhow::Result<()> {
    let root = temp_vault("resource-collision");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(root.join(".nask/templates/docs/epic"))?;
    fs::write(
        root.join(".nask/templates/docs/epic/epic.md"),
        "DOC-SIDE-EPIC-SHADOW\n",
    )?;
    fs::create_dir_all(root.join(".nask/templates/issues"))?;
    fs::write(
        root.join(".nask/templates/issues/adr.md"),
        "ISSUE-SIDE-ADR-SHADOW\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let doc_epic = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/epic"))
        .await?;
    let doc_epic_text = match &doc_epic.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("expected text resource, got {other:?}"),
    };
    assert_eq!(doc_epic_text, "DOC-SIDE-EPIC-SHADOW");

    let issue_epic = client
        .read_resource(ReadResourceRequestParams::new(
            "nask://template/issues/epic",
        ))
        .await?;
    let issue_epic_text = match &issue_epic.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("expected text resource, got {other:?}"),
    };
    assert!(
        issue_epic_text.contains("### Definition of Done"),
        "{issue_epic_text}"
    );
    assert_ne!(doc_epic_text, issue_epic_text);

    let doc_adr = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/adr"))
        .await?;
    let doc_adr_text = match &doc_adr.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("expected text resource, got {other:?}"),
    };
    assert!(doc_adr_text.contains("### Context"), "{doc_adr_text}");

    let issue_adr = client
        .read_resource(ReadResourceRequestParams::new("nask://template/issues/adr"))
        .await?;
    let issue_adr_text = match &issue_adr.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("expected text resource, got {other:?}"),
    };
    assert_eq!(issue_adr_text, "ISSUE-SIDE-ADR-SHADOW");

    let listed = client.list_all_resources().await?;
    for uri in [
        "nask://template/docs/epic",
        "nask://template/issues/epic",
        "nask://template/docs/adr",
        "nask://template/issues/adr",
    ] {
        let resource = listed
            .iter()
            .find(|resource| resource.uri == uri)
            .unwrap_or_else(|| panic!("listing must carry {uri}"));
        assert_eq!(
            resource.mime_type.as_deref(),
            Some("text/markdown"),
            "{uri}"
        );
    }
    let doc_epic_listed = listed
        .iter()
        .find(|resource| resource.uri == "nask://template/docs/epic")
        .expect("docs/epic listed");
    assert_eq!(doc_epic_listed.title.as_deref(), Some("Doc template: epic"));
    let issue_epic_listed = listed
        .iter()
        .find(|resource| resource.uri == "nask://template/issues/epic")
        .expect("issues/epic listed");
    assert_eq!(
        issue_epic_listed.title.as_deref(),
        Some("Issue template: epic")
    );

    let docs_completion = client
        .peer()
        .complete_resource_argument("nask://template/docs/{name}", "name", "epic", None)
        .await?;
    assert_eq!(
        docs_completion.values,
        vec!["epic".to_string()],
        "{docs_completion:?}"
    );
    let issues_completion = client
        .peer()
        .complete_resource_argument("nask://template/issues/{name}", "name", "epic", None)
        .await?;
    assert_eq!(
        issues_completion.values,
        vec!["epic".to_string()],
        "{issues_completion:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn schema_resource_reflects_doc_types_overrides() -> anyhow::Result<()> {
    // `nask://schema` is the config/schema surface — it
    // serves the EFFECTIVE schema (built-in + nask.yaml doc_types
    // overrides), so MCP clients see the same manifests the tools
    // enforce.
    let root = temp_vault("schema-override");
    let vault = Vault::init(&root, "TEST")?;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"Override Only\"\n        kind: required\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let schema = client
        .read_resource(ReadResourceRequestParams::new("nask://schema"))
        .await?;
    let schema_text = match &schema.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    // Parse the effective schema: the `doc` entry carries exactly the
    // override's section, and the built-in sections are gone.
    let parsed: serde_yaml::Value = serde_yaml::from_str(&schema_text).expect("schema YAML");
    let doc_entry = &parsed["doc_types"]["doc"];
    let sections = doc_entry["sections"].as_sequence().expect("sections list");
    assert_eq!(
        sections.len(),
        1,
        "override must replace sections: {sections:?}"
    );
    assert_eq!(
        sections[0]["name"].as_str(),
        Some("Override Only"),
        "{sections:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_template_cannot_see_doc_side_shadow() -> anyhow::Result<()> {
    // At the MCP layer: a doc-side shadow carrying frontmatter must not
    // leak verbatim into issue bodies. `issue_create` with the shadow's
    // name errors with template-not-found — the doc registry is
    // invisible to the issue registry.
    let root = temp_vault("issue-doc-shadow");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(root.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        root.join(".nask/templates/docs/incident/incident.md"),
        "---\nseverity: \"\"\n---\n\n# Incident\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "X",
                "template": "incident"
            }))),
        )
        .await?;
    assert!(
        created.is_error.unwrap_or(false),
        "doc-side shadow must not be usable as an issue template: {}",
        first_text(&created)
    );
    let message = first_text(&created);
    let mut valid = nask_core::template::builtin_issue_template_names();
    valid.sort_unstable();
    assert!(
        message.contains(&format!(
            "template not found: incident (valid: {})",
            valid.join(", ")
        )),
        "{message}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_splits_user_template_frontmatter() -> anyhow::Result<()> {
    // At the MCP layer: an issue-side user
    // template carrying a frontmatter block renders body-only — the
    // block is split off and never lands in the Description (a raw `---`
    // block would lint dirty: MD065/MD003/MD022).
    let root = temp_vault("issue-template-fm");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(root.join(".nask/templates/issues")).unwrap();
    fs::write(
        root.join(".nask/templates/issues/task.md"),
        "---\nseverity: \"\"\n---\n\n# {{ title }}\n\n## Custom section\n\n- TBD\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Frontmatter split",
                "template": "task"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    let id = created_json["id"].as_str().expect("issue id").to_string();

    let vault = Vault::discover(&root).expect("discover vault");
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("find issue path");
    let file = fs::read_to_string(&issue_path)?;
    // The body region (after the issue's own frontmatter) carries the
    // rendered template minus the template's frontmatter block.
    let body = file.splitn(3, "---").nth(2).unwrap_or_default();
    assert!(body.contains("## Custom section"), "{file}");
    assert!(
        !body.contains("severity:"),
        "template frontmatter must not leak into the body: {file}"
    );
    assert!(
        !body.contains("---"),
        "raw frontmatter fence must not appear in the body: {file}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn custom_doc_type_create_and_schema_include_it() -> anyhow::Result<()> {
    // At the MCP layer: a new doc type registered via
    // doc_types shows up in the nask://schema resource (the "type
    // list" agents read) and `doc_create` creates from its template.
    let root = temp_vault("custom-type-mcp");
    let vault = Vault::init(&root, "TEST")?;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndoc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n      severity:\n        kind: mandatory\n",
    )?;
    fs::create_dir_all(root.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        root.join(".nask/templates/docs/incident/incident.md"),
        "---\nseverity: \"high\"\n---\n\n# {{ title }}\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    // The effective schema resource lists the custom type.
    let schema = client
        .read_resource(ReadResourceRequestParams::new("nask://schema"))
        .await?;
    let schema_text = match &schema.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    let parsed: serde_yaml::Value = serde_yaml::from_str(&schema_text).expect("schema YAML");
    assert!(
        parsed["doc_types"]["incident"].as_mapping().is_some(),
        "custom type must be in the served schema"
    );

    // doc_create works end-to-end for the custom type.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "incident",
                "title": "Server down"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    assert_eq!(created_json["doc_type"], "incident");
    // The template's frontmatter filled the mandatory severity.
    let vault = Vault::discover(&root).expect("discover vault");
    let doc = nask_core::doc::read_doc(&vault, created_json["id"].as_str().expect("doc id"))?;
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(
        fm.get("severity").and_then(serde_yaml::Value::as_str),
        Some("high")
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn disabled_templates_hidden_from_resources_unless_shadowed() -> anyhow::Result<()> {
    // Disabled built-ins disappear from the resource
    // list; a user shadow of a disabled name stays listed (the shadow
    // wins); non-disabled templates are unaffected.
    let root = temp_vault("disabled-resources");
    let vault = Vault::init(&root, "TEST")?;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndisabled_templates:\n  - decision-log\n  - adr\n",
    )?;
    fs::create_dir_all(root.join(".nask/templates/docs/adr")).unwrap();
    fs::write(
        root.join(".nask/templates/docs/adr/adr.md"),
        "Custom shadow body\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let resources = client.list_all_resources().await?;
    let uris: Vec<String> = resources
        .iter()
        .map(|resource| resource.uri.clone())
        .collect();
    assert!(
        !uris.contains(&"nask://template/docs/decision-log".to_string()),
        "disabled template must not be advertised: {uris:?}"
    );
    assert!(
        uris.contains(&"nask://template/docs/adr".to_string()),
        "user shadow of a disabled built-in must stay listed: {uris:?}"
    );
    assert!(
        uris.contains(&"nask://template/docs/doc".to_string()),
        "non-disabled template must stay listed: {uris:?}"
    );
    // Reading the shadow works; reading the unshadowed disabled template
    // errors.
    let shadow = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/adr"))
        .await?;
    let shadow_text = match &shadow.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => panic!("expected text resource"),
    };
    assert!(shadow_text.contains("Custom shadow body"), "{shadow_text}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn malformed_disabled_templates_fails_resources_list_loudly() -> anyhow::Result<()> {
    // A malformed `disabled_templates:` block must not silently list
    // every template as enabled in the resources list (the review found
    // `unwrap_or_default` hid the config error) — the list surfaces the
    // config error like every use site (create, read_resource), instead
    // of advertising templates whose use fails.
    let root = temp_vault("malformed-disabled");
    let vault = Vault::init(&root, "TEST")?;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndisabled_templates:\n  - 42\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let resources = client.list_all_resources().await;
    assert!(
        matches!(resources, Err(ServiceError::McpError(_))),
        "resources list must surface the config error, got {resources:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn validate_after_external_edit_reports_no_hash_finding() -> anyhow::Result<()> {
    let root = temp_vault("validate-hash");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // Create a doc, then hand-edit its frontmatter. The stored
    // content_hash is gone, so validate must not
    // report a [HASH] finding — git is the integrity layer.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Drift me"
            }))),
        )
        .await?;
    let created_json = created.structured_content.expect("structured content");
    let path = created_json["path"].as_str().expect("doc path");
    let file = fs::read_to_string(root.join(path))?;
    fs::write(
        root.join(path),
        file.replace("title: Drift me", "title: Drifted"),
    )?;

    let result = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    if let Some(violations) = report.get("violations") {
        let violations = violations.as_array().expect("violations array");
        assert!(
            violations.iter().all(|violation| {
                !violation
                    .as_str()
                    .is_some_and(|message| message.contains("[HASH]"))
            }),
            "no [HASH] violation may fire after an external edit: {violations:?}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn validate_includes_lint_findings_and_block_validation() -> anyhow::Result<()> {
    let root = temp_vault("validate-lint");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Broken Diagram",
                "body": "# Broken Diagram\n\n### Skipped Heading\n\n```mermaid\nflorwchart TD\nA-->B\n```\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );

    let result = client
        .call_tool(CallToolRequestParams::new("validate"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("structured content");
    assert!(report["validated"].as_u64().is_some());
    assert!(
        report.get("violations").is_none(),
        "empty violations are omitted: {report}"
    );
    // ...and the new `findings` field carries the lint reports.
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:?}");
    let file = &findings[0];
    assert!(
        file["path"].as_str().unwrap().contains("broken-diagram.md"),
        "{file:?}"
    );
    // The heading skip surfaces as an MD001 finding with a position.
    let rules = file["findings"].as_array().expect("rule findings");
    let md001 = rules
        .iter()
        .find(|finding| finding["rule"] == "MD001")
        .unwrap_or_else(|| panic!("MD001 missing: {rules:?}"));
    assert!(md001["line"].as_u64().unwrap() >= 1);
    // The broken mermaid block is reported with the rendering impact.
    let blocks = file["blocks"].as_array().expect("blocks array");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["pass"], false);
    assert_eq!(blocks[0]["lang"], "mermaid");
    assert!(
        blocks[0]["message"]
            .as_str()
            .unwrap()
            .contains("will not render"),
        "{blocks:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn missing_resource_is_invalid_params_under_2026_07_28() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("missing-resource"), "TEST")?).await;

    for uri in [
        "nask://does-not-exist",
        "nask://template/docs/",
        "nask://template/issues/",
        "nask://template/docs/nope",
        "nask://template/issues/nope",
        "nask://template/nope",
    ] {
        let error = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await
            .expect_err("missing resource should error");
        let data = match error {
            ServiceError::McpError(data) => data,
            other => panic!("expected McpError for {uri}, got {other:?}"),
        };
        assert_eq!(data.code, ErrorCode::INVALID_PARAMS, "{uri}");
        assert_eq!(
            data.data,
            Some(json!({ "uri": uri })),
            "{uri}: missing/empty/unknown template errors carry the URI data"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn template_config_error_is_invalid_params_without_data() -> anyhow::Result<()> {
    let root = temp_vault("template-config-error");
    let vault = Vault::init(&root, "TEST")?;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndisabled_templates:\n  - nope\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let error = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/adr"))
        .await
        .expect_err("malformed disabled_templates must error");
    let data = match error {
        ServiceError::McpError(data) => data,
        other => panic!("expected McpError, got {other:?}"),
    };
    assert_eq!(data.code, ErrorCode::INVALID_PARAMS);
    assert!(data.data.is_none(), "{:?}", data.data);
    let message = data.message.to_string();
    assert!(
        message.contains("template docs/adr:"),
        "the error names the side-scoped template: {message}"
    );
    assert!(
        message.contains("disabled_templates"),
        "the error carries the config failure: {message}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn invalid_named_user_templates_are_absent_from_mcp_listing_and_completion()
-> anyhow::Result<()> {
    let root = temp_vault("resource-invalid-names");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(root.join(".nask/templates/docs/a:b"))?;
    fs::write(
        root.join(".nask/templates/docs/a:b/a:b.md"),
        "INVALID-DOC\n",
    )?;
    fs::create_dir_all(root.join(".nask/templates/issues"))?;
    fs::write(
        root.join(".nask/templates/issues/c:d.md"),
        "INVALID-ISSUE\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let listed = client.list_all_resources().await?;
    let uris: Vec<String> = listed.iter().map(|resource| resource.uri.clone()).collect();
    for uri in ["nask://template/docs/a:b", "nask://template/issues/c:d"] {
        assert!(!uris.contains(&uri.to_string()), "{uri}: {uris:?}");
    }
    let docs = client
        .peer()
        .complete_resource_argument("nask://template/docs/{name}", "name", "", None)
        .await?;
    assert!(!docs.values.contains(&"a:b".to_string()), "{docs:?}");
    let issues = client
        .peer()
        .complete_resource_argument("nask://template/issues/{name}", "name", "", None)
        .await?;
    assert!(!issues.values.contains(&"c:d".to_string()), "{issues:?}");
    for uri in ["nask://template/docs/a:b", "nask://template/issues/c:d"] {
        let error = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await
            .expect_err("invalid template name must be rejected");
        match error {
            ServiceError::McpError(data) => assert!(
                data.message.to_string().contains("unknown resource"),
                "{uri}: {}",
                data.message
            ),
            other => panic!("expected McpError for {uri}, got {other:?}"),
        }
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn prompts_listed_and_gettable() -> anyhow::Result<()> {
    let (server_handle, client) = spawn_server(Vault::init(&temp_vault("prompts"), "TEST")?).await;

    let prompts = client.list_all_prompts().await?;
    let names: Vec<&str> = prompts.iter().map(|prompt| prompt.name.as_str()).collect();
    assert!(names.contains(&"vault_guide"), "{names:?}");
    assert!(names.contains(&"new_adr"), "{names:?}");
    assert!(names.contains(&"triage_issue"), "{names:?}");
    assert!(names.contains(&"create_issue"), "{names:?}");
    assert!(names.contains(&"file_finding"), "{names:?}");
    assert!(names.contains(&"plan_work"), "{names:?}");
    assert_eq!(names.len(), 6, "expected six prompts: {names:?}");
    // Every prompt advertises a single-line plain-prose description and
    // every argument advertises a plain-prose description.
    for prompt in &prompts {
        let description = prompt
            .description
            .as_deref()
            .unwrap_or_else(|| panic!("missing description for {}", prompt.name));
        assert!(
            !description.contains('\n') && !description.contains('`'),
            "{} description must be plain prose: {description}",
            prompt.name
        );
        for argument in prompt.arguments.iter().flatten() {
            let argument_description = argument.description.as_deref().unwrap_or_else(|| {
                panic!(
                    "{} argument {} lacks a description",
                    prompt.name, argument.name
                )
            });
            assert!(
                !argument_description.contains('\n')
                    && !argument_description.contains('`')
                    && !argument_description.contains("://"),
                "{} argument {} description must be plain prose: {argument_description}",
                prompt.name,
                argument.name
            );
        }
    }
    // Argument contracts: vault_guide takes none, new_adr requires title
    // with an optional status, triage_issue requires issue_id, create_issue
    // requires title with an optional issue_type, file_finding requires
    // title with an optional severity, plan_work requires issue_id.
    let find_prompt = |name: &str| {
        prompts
            .iter()
            .find(|prompt| prompt.name == name)
            .unwrap_or_else(|| panic!("missing prompt {name}"))
    };
    assert!(
        find_prompt("vault_guide")
            .arguments
            .as_ref()
            .is_none_or(Vec::is_empty),
        "vault_guide takes no arguments"
    );
    let adr_args: Vec<(&str, Option<bool>)> = find_prompt("new_adr")
        .arguments
        .as_ref()
        .expect("new_adr advertises arguments")
        .iter()
        .map(|argument| (argument.name.as_str(), argument.required))
        .collect();
    assert!(
        adr_args.contains(&("title", Some(true))),
        "new_adr title is required: {adr_args:?}"
    );
    assert!(
        adr_args.contains(&("status", Some(false))),
        "new_adr status is optional: {adr_args:?}"
    );
    let triage_args: Vec<(&str, Option<bool>)> = find_prompt("triage_issue")
        .arguments
        .as_ref()
        .expect("triage_issue advertises arguments")
        .iter()
        .map(|argument| (argument.name.as_str(), argument.required))
        .collect();
    assert!(
        triage_args.contains(&("issue_id", Some(true))),
        "triage_issue issue_id is required: {triage_args:?}"
    );
    let create_args: Vec<(&str, Option<bool>)> = find_prompt("create_issue")
        .arguments
        .as_ref()
        .expect("create_issue advertises arguments")
        .iter()
        .map(|argument| (argument.name.as_str(), argument.required))
        .collect();
    assert!(
        create_args.contains(&("title", Some(true))),
        "create_issue title is required: {create_args:?}"
    );
    assert!(
        create_args.contains(&("issue_type", Some(false))),
        "create_issue issue_type is optional: {create_args:?}"
    );
    let finding_args: Vec<(&str, Option<bool>)> = find_prompt("file_finding")
        .arguments
        .as_ref()
        .expect("file_finding advertises arguments")
        .iter()
        .map(|argument| (argument.name.as_str(), argument.required))
        .collect();
    assert!(
        finding_args.contains(&("title", Some(true))),
        "file_finding title is required: {finding_args:?}"
    );
    assert!(
        finding_args.contains(&("severity", Some(false))),
        "file_finding severity is optional: {finding_args:?}"
    );
    let plan_args: Vec<(&str, Option<bool>)> = find_prompt("plan_work")
        .arguments
        .as_ref()
        .expect("plan_work advertises arguments")
        .iter()
        .map(|argument| (argument.name.as_str(), argument.required))
        .collect();
    assert!(
        plan_args.contains(&("issue_id", Some(true))),
        "plan_work issue_id is required: {plan_args:?}"
    );

    let guide = client
        .get_prompt(GetPromptRequestParams::new("vault_guide"))
        .await?;
    assert_ne!(guide.messages.len(), 0, "vault_guide must return messages");
    let guide_text = guide.messages[0]
        .content
        .as_text()
        .expect("vault_guide text message")
        .text
        .clone();
    assert!(
        guide_text.contains("`doctor_fix`"),
        "vault_guide names the MCP doctor tool: {guide_text}"
    );
    assert!(
        !guide_text.contains("nask vault doctor fix"),
        "vault_guide must not route an MCP client through the CLI: {guide_text}"
    );

    let adr = client
        .get_prompt(
            GetPromptRequestParams::new("new_adr")
                .with_arguments(args(&json!({"title": "Choose a protocol"}))),
        )
        .await?;
    assert!(
        adr.description
            .as_deref()
            .is_some_and(|description| description.contains("Choose a protocol"))
    );
    assert_eq!(adr.messages.len(), 1, "new_adr returns one message");
    let adr_text = adr.messages[0]
        .content
        .as_text()
        .expect("new_adr text message")
        .text
        .clone();
    assert!(
        adr_text.contains("fields {\"status\": \"proposed\"}"),
        "new_adr wires the default status into doc_create fields: {adr_text}"
    );

    // An empty title is rejected at the protocol level.
    let error = client
        .get_prompt(
            GetPromptRequestParams::new("new_adr").with_arguments(args(&json!({"title": " "}))),
        )
        .await
        .expect_err("empty title should error");
    assert!(matches!(error, ServiceError::McpError(_)));

    // triage_issue resolves the issue and returns the preflight read and
    // the accurate nask://schema description.
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Broken sync"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let issue_id = created.structured_content.expect("issue created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let triage = client
        .get_prompt(
            GetPromptRequestParams::new("triage_issue")
                .with_arguments(args(&json!({"issue_id": issue_id}))),
        )
        .await?;
    assert_eq!(triage.messages.len(), 1, "triage_issue returns one message");
    assert_eq!(triage.messages[0].role, rmcp::model::Role::User);
    let triage_text = triage.messages[0]
        .content
        .as_text()
        .expect("triage_issue text message")
        .text
        .clone();
    assert!(triage_text.contains(&issue_id), "{triage_text}");
    assert!(
        triage_text.contains("Read the issue first with the read tool"),
        "triage_issue names the preflight read: {triage_text}"
    );
    assert!(
        triage_text
            .contains("doc-type manifest and any declared issue_fields: overrides are served"),
        "triage_issue describes the nask://schema contract: {triage_text}"
    );
    assert!(
        triage
            .description
            .as_deref()
            .is_some_and(|description| description.contains(&issue_id)),
        "triage_issue description names the issue"
    );

    // An unknown issue id is rejected at the protocol level.
    let missing = client
        .get_prompt(
            GetPromptRequestParams::new("triage_issue")
                .with_arguments(args(&json!({"issue_id": "TEST-nope"}))),
        )
        .await
        .expect_err("unknown issue should error");
    assert!(matches!(missing, ServiceError::McpError(_)));

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn create_issue_prompt_validates_and_renders() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("create-issue-prompt"), "TEST")?).await;

    let created = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue")
                .with_arguments(args(&json!({"title": "Capture the sync gap"}))),
        )
        .await?;
    assert_eq!(
        created.messages.len(),
        1,
        "create_issue returns one message"
    );
    assert_eq!(created.messages[0].role, rmcp::model::Role::User);
    let created_text = created.messages[0]
        .content
        .as_text()
        .expect("create_issue text message")
        .text
        .clone();
    assert!(
        created_text.contains("\"Capture the sync gap\""),
        "{created_text}"
    );
    assert!(
        created_text.contains("with type task"),
        "create_issue applies the default type: {created_text}"
    );
    assert!(created_text.contains("Preflight:"), "{created_text}");
    assert!(created_text.contains("vault_info"), "{created_text}");
    assert!(created_text.contains("nask://schema"), "{created_text}");
    assert!(
        created_text.contains("configures no projects"),
        "a single-board vault states that project is not required: {created_text}"
    );
    assert!(
        created_text.contains("priority, label, and fields"),
        "create_issue names the label wire argument: {created_text}"
    );
    assert!(
        created_text.contains("the read entry carries its path"),
        "create_issue sources the issue path from the read-back: {created_text}"
    );
    assert!(created_text.contains("Output contract:"), "{created_text}");
    assert!(created_text.contains("Recovery:"), "{created_text}");
    assert!(created_text.contains("applied:false"), "{created_text}");
    assert!(
        created
            .description
            .as_deref()
            .is_some_and(|description| description.contains("Capture the sync gap")),
        "create_issue description names the title"
    );

    let typed = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue").with_arguments(args(
                &json!({"title": "Capture the sync gap", "issue_type": "bug"}),
            )),
        )
        .await?;
    let typed_text = typed.messages[0]
        .content
        .as_text()
        .expect("typed create_issue text message")
        .text
        .clone();
    assert!(typed_text.contains("with type bug"), "{typed_text}");

    let blank_title = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue")
                .with_arguments(args(&json!({"title": "  "}))),
        )
        .await
        .expect_err("blank title should error");
    let ServiceError::McpError(blank_title) = blank_title else {
        panic!("expected McpError, got {blank_title:?}");
    };
    assert_eq!(blank_title.code, ErrorCode::INVALID_PARAMS);
    assert!(
        blank_title.message.contains("title") && blank_title.message.contains("not be blank"),
        "blank title error names the argument and fix: {}",
        blank_title.message
    );

    let blank_type = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue").with_arguments(args(
                &json!({"title": "Capture the sync gap", "issue_type": " "}),
            )),
        )
        .await
        .expect_err("blank issue_type should error");
    let ServiceError::McpError(blank_type) = blank_type else {
        panic!("expected McpError, got {blank_type:?}");
    };
    assert_eq!(blank_type.code, ErrorCode::INVALID_PARAMS);
    assert!(
        blank_type.message.contains("issue_type") && blank_type.message.contains("not be blank"),
        "blank issue_type error names the argument: {}",
        blank_type.message
    );

    let unknown_type = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue").with_arguments(args(
                &json!({"title": "Capture the sync gap", "issue_type": "story"}),
            )),
        )
        .await
        .expect_err("unknown issue_type should error");
    let ServiceError::McpError(unknown_type) = unknown_type else {
        panic!("expected McpError, got {unknown_type:?}");
    };
    assert_eq!(unknown_type.code, ErrorCode::INVALID_PARAMS);
    assert!(
        unknown_type.message.contains("issue_type")
            && unknown_type.message.contains("must be one of")
            && unknown_type.message.contains("bug"),
        "unknown issue_type error lists the configured types: {}",
        unknown_type.message
    );

    let missing_title = client
        .get_prompt(GetPromptRequestParams::new("create_issue"))
        .await
        .expect_err("omitted title should error");
    let ServiceError::McpError(missing_title) = missing_title else {
        panic!("expected McpError, got {missing_title:?}");
    };
    assert_eq!(missing_title.code, ErrorCode::INVALID_PARAMS);
    assert!(
        missing_title.message.contains("title"),
        "missing title error names the argument: {}",
        missing_title.message
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn create_issue_prompt_validates_against_the_vault_type_map() -> anyhow::Result<()> {
    let root = temp_vault("create-issue-type-map");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ntypes:\n  task: {}\n  incident: {}\n",
    )?;

    let configured = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue").with_arguments(args(
                &json!({"title": "Capture the incident", "issue_type": "incident"}),
            )),
        )
        .await?;
    let configured_text = configured.messages[0]
        .content
        .as_text()
        .expect("create_issue text message")
        .text
        .clone();
    assert!(
        configured_text.contains("with type incident"),
        "a vault-configured type is accepted: {configured_text}"
    );
    assert!(
        configured_text.contains("configured issue types are incident, task"),
        "the rendered prompt lists the vault's types: {configured_text}"
    );

    let unconfigured = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue").with_arguments(args(
                &json!({"title": "Capture the incident", "issue_type": "bug"}),
            )),
        )
        .await
        .expect_err("a built-in type absent from the vault map should error");
    let ServiceError::McpError(unconfigured) = unconfigured else {
        panic!("expected McpError, got {unconfigured:?}");
    };
    assert_eq!(unconfigured.code, ErrorCode::INVALID_PARAMS);
    assert!(
        unconfigured
            .message
            .contains("must be one of: incident, task (found \"bug\")"),
        "the error lists the vault's configured types: {}",
        unconfigured.message
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn create_issue_prompt_renders_the_project_requirement() -> anyhow::Result<()> {
    let root = temp_vault("create-issue-projects");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\nprojects:\n  - alpha\n  - beta\n",
    )?;

    let created = client
        .get_prompt(
            GetPromptRequestParams::new("create_issue")
                .with_arguments(args(&json!({"title": "Capture the project work"}))),
        )
        .await?;
    let created_text = created.messages[0]
        .content
        .as_text()
        .expect("create_issue text message")
        .text
        .clone();
    assert!(
        created_text.contains("requires project on every issue"),
        "a projects: vault states the project requirement: {created_text}"
    );
    assert!(
        created_text.contains("configured projects: alpha, beta"),
        "the prompt lists the configured projects: {created_text}"
    );

    let finding = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding")
                .with_arguments(args(&json!({"title": "Project finding"}))),
        )
        .await?;
    let finding_text = finding.messages[0]
        .content
        .as_text()
        .expect("file_finding text message")
        .text
        .clone();
    assert!(
        finding_text.contains("requires project on every issue")
            && finding_text.contains("configured projects: alpha, beta"),
        "file_finding carries the same project requirement: {finding_text}"
    );

    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Project slice parent",
                "project": "alpha",
            }))),
        )
        .await?;
    assert!(!issue.is_error.unwrap_or(false), "{}", first_text(&issue));
    let issue_id = issue.structured_content.expect("issue created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let plan = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": issue_id}))),
        )
        .await?;
    let plan_text = plan.messages[0]
        .content
        .as_text()
        .expect("plan_work text message")
        .text
        .clone();
    assert!(
        plan_text.contains("requires project on every issue")
            && plan_text.contains("configured projects: alpha, beta"),
        "plan_work carries the same project requirement: {plan_text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn file_finding_prompt_validates_and_renders() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("file-finding-prompt"), "TEST")?).await;

    let finding = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding").with_arguments(args(
                &json!({"title": "Stale token accepted", "severity": "Major"}),
            )),
        )
        .await?;
    assert_eq!(
        finding.messages.len(),
        1,
        "file_finding returns one message"
    );
    assert_eq!(finding.messages[0].role, rmcp::model::Role::User);
    let text = finding.messages[0]
        .content
        .as_text()
        .expect("file_finding text message")
        .text
        .clone();
    assert!(text.contains("\"Stale token accepted\""), "{text}");
    assert!(text.contains("Set the severity field to Major."), "{text}");
    assert!(
        text.contains("configured issue types are bug, epic, feature, sub-issue, task"),
        "file_finding renders the vault's issue types: {text}"
    );
    assert!(text.contains("default type is task"), "{text}");
    assert!(
        text.contains(
            "bug issue with the bug template when the vault configures that type and template"
        ),
        "file_finding phrases the bug type and template conditionally: {text}"
    );
    assert!(text.contains("Preflight:"), "{text}");
    assert!(
        text.contains("read the affected vault document with the read tool"),
        "{text}"
    );
    assert!(
        text.contains("inspect the affected source or configuration file with your own file tools"),
        "{text}"
    );
    assert!(text.contains("Output contract:"), "{text}");
    assert!(text.contains("Recovery:"), "{text}");
    assert!(text.contains("applied:false"), "{text}");
    assert!(
        finding
            .description
            .as_deref()
            .is_some_and(|description| description.contains("Stale token accepted")),
        "file_finding description names the title"
    );

    let unspecified = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding")
                .with_arguments(args(&json!({"title": "Stale token accepted"}))),
        )
        .await?;
    let unspecified_text = unspecified.messages[0]
        .content
        .as_text()
        .expect("file_finding text message")
        .text
        .clone();
    assert!(
        unspecified_text.contains(
            "Assess the severity from the evidence using Blocker, Critical, Major, Minor, or SeverityUnassigned, and set that value before creating."
        ),
        "omitted severity routes to an evidence-based assessment: {unspecified_text}"
    );
    assert!(
        !unspecified_text.contains("set to unspecified"),
        "omitted severity does not render an unspecified assignment: {unspecified_text}"
    );

    let blank_title = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding")
                .with_arguments(args(&json!({"title": "\t"}))),
        )
        .await
        .expect_err("blank title should error");
    let ServiceError::McpError(blank_title) = blank_title else {
        panic!("expected McpError, got {blank_title:?}");
    };
    assert_eq!(blank_title.code, ErrorCode::INVALID_PARAMS);
    assert!(
        blank_title.message.contains("title") && blank_title.message.contains("not be blank"),
        "blank title error names the argument and fix: {}",
        blank_title.message
    );

    let blank_severity = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding").with_arguments(args(
                &json!({"title": "Stale token accepted", "severity": "   "}),
            )),
        )
        .await
        .expect_err("blank severity should error");
    let ServiceError::McpError(blank_severity) = blank_severity else {
        panic!("expected McpError, got {blank_severity:?}");
    };
    assert_eq!(blank_severity.code, ErrorCode::INVALID_PARAMS);
    assert!(
        blank_severity.message.contains("severity")
            && blank_severity.message.contains("not be blank"),
        "blank severity error names the argument: {}",
        blank_severity.message
    );

    let unknown_severity = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding").with_arguments(args(
                &json!({"title": "Stale token accepted", "severity": "Huge"}),
            )),
        )
        .await
        .expect_err("unknown severity should error");
    let ServiceError::McpError(unknown_severity) = unknown_severity else {
        panic!("expected McpError, got {unknown_severity:?}");
    };
    assert_eq!(unknown_severity.code, ErrorCode::INVALID_PARAMS);
    assert!(
        unknown_severity.message.contains("severity")
            && unknown_severity.message.contains("must be one of")
            && unknown_severity.message.contains("Blocker")
            && unknown_severity.message.contains("SeverityUnassigned"),
        "unknown severity error lists the allowed values: {}",
        unknown_severity.message
    );

    let missing_title = client
        .get_prompt(GetPromptRequestParams::new("file_finding"))
        .await
        .expect_err("omitted title should error");
    let ServiceError::McpError(missing_title) = missing_title else {
        panic!("expected McpError, got {missing_title:?}");
    };
    assert_eq!(missing_title.code, ErrorCode::INVALID_PARAMS);
    assert!(
        missing_title.message.contains("title"),
        "missing title error names the argument: {}",
        missing_title.message
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn file_finding_prompt_validates_against_the_vault_type_map() -> anyhow::Result<()> {
    let root = temp_vault("file-finding-type-map");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ntypes:\n  task: {}\n  incident: {}\n",
    )?;

    let finding = client
        .get_prompt(
            GetPromptRequestParams::new("file_finding")
                .with_arguments(args(&json!({"title": "Capture the incident"}))),
        )
        .await?;
    let text = finding.messages[0]
        .content
        .as_text()
        .expect("file_finding text message")
        .text
        .clone();
    assert!(
        text.contains("configured issue types are incident, task"),
        "a custom type map is rendered instead of the built-in list: {text}"
    );
    assert!(
        text.contains("default type is task"),
        "the vault default type is rendered: {text}"
    );
    assert!(
        text.contains(
            "bug issue with the bug template when the vault configures that type and template"
        ),
        "the bug type and template are conditional: {text}"
    );
    assert!(!text.contains("bug, epic"), "{text}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn plan_work_prompt_validates_and_renders() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("plan-work-prompt"), "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Ship the prompt"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let issue_id = created.structured_content.expect("issue created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let plan = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": issue_id}))),
        )
        .await?;
    assert_eq!(plan.messages.len(), 1, "plan_work returns one message");
    assert_eq!(plan.messages[0].role, rmcp::model::Role::User);
    let text = plan.messages[0]
        .content
        .as_text()
        .expect("plan_work text message")
        .text
        .clone();
    assert!(text.contains(&issue_id), "{text}");
    assert!(text.contains("Ship the prompt"), "{text}");
    assert!(
        text.contains("type task, currently open"),
        "plan_work names the parent type and status: {text}"
    );
    assert!(
        text.contains(&format!(
            "Issue {issue_id} has type task, which can parent children."
        )),
        "a non-leaf parent states that it can parent: {text}"
    );
    assert!(
        !text.contains("missing or unreadable"),
        "plan_work does not carry unreachable not-found recovery copy: {text}"
    );
    assert!(
        text.contains("configures no projects")
            && text.contains("pass project only when the request names one"),
        "plan_work states the no-project note on a single-board vault: {text}"
    );
    assert!(text.contains("Preflight:"), "{text}");
    assert!(
        text.contains("read the issue first with the read tool"),
        "{text}"
    );
    assert!(
        text.contains("List its live children with the list tool"),
        "{text}"
    );
    assert!(text.contains("Output contract:"), "{text}");
    assert!(text.contains("Recovery:"), "{text}");
    assert!(text.contains("applied:false"), "{text}");
    assert!(
        plan.description
            .as_deref()
            .is_some_and(|description| description.contains(&issue_id)),
        "plan_work description names the issue"
    );

    let lowercase = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": issue_id.to_lowercase()}))),
        )
        .await?;
    let lowercase_text = lowercase.messages[0]
        .content
        .as_text()
        .expect("plan_work text message")
        .text
        .clone();
    assert!(
        lowercase_text.contains(&issue_id),
        "a lowercase issue id resolves the exact id case-insensitively: {lowercase_text}"
    );

    let by_title = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": "ship the prompt"}))),
        )
        .await?;
    let by_title_text = by_title.messages[0]
        .content
        .as_text()
        .expect("plan_work text message")
        .text
        .clone();
    assert!(
        by_title_text.contains(&issue_id),
        "title substring resolves the issue: {by_title_text}"
    );

    let blank = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": "   "}))),
        )
        .await
        .expect_err("blank issue_id should error");
    let ServiceError::McpError(blank) = blank else {
        panic!("expected McpError, got {blank:?}");
    };
    assert_eq!(blank.code, ErrorCode::INVALID_PARAMS);
    assert!(
        blank.message.contains("issue_id") && blank.message.contains("not be blank"),
        "blank issue_id error names the argument and fix: {}",
        blank.message
    );

    let missing = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": "TEST-nope"}))),
        )
        .await
        .expect_err("unknown issue should error");
    let ServiceError::McpError(missing) = missing else {
        panic!("expected McpError, got {missing:?}");
    };
    assert_eq!(missing.code, ErrorCode::INVALID_PARAMS);
    assert!(
        missing.message.contains("issue not found") && missing.message.contains("list issues"),
        "unknown issue error names the recovery: {}",
        missing.message
    );

    let omitted = client
        .get_prompt(GetPromptRequestParams::new("plan_work"))
        .await
        .expect_err("omitted issue_id should error");
    let ServiceError::McpError(omitted) = omitted else {
        panic!("expected McpError, got {omitted:?}");
    };
    assert_eq!(omitted.code, ErrorCode::INVALID_PARAMS);
    assert!(
        omitted.message.contains("issue_id"),
        "missing issue_id error names the argument: {}",
        omitted.message
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn plan_work_prompt_rejects_ambiguous_title_substring() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("plan-work-ambiguous"), "TEST")?).await;
    let mut created_issues = Vec::new();
    for title in ["Ship the prompt", "Ship the prompt layer"] {
        let created = client
            .call_tool(
                CallToolRequestParams::new("issue_create")
                    .with_arguments(args(&json!({"title": title}))),
            )
            .await?;
        assert!(
            !created.is_error.unwrap_or(false),
            "{}",
            first_text(&created)
        );
        let id = created.structured_content.expect("issue created")["id"]
            .as_str()
            .expect("issue id")
            .to_string();
        created_issues.push((id, title));
    }

    let error = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": "ship the prompt"}))),
        )
        .await
        .expect_err("an ambiguous title substring should error");
    let ServiceError::McpError(error) = error else {
        panic!("expected McpError, got {error:?}");
    };
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.contains("multiple issues"),
        "ambiguity error names the collision: {}",
        error.message
    );
    for (id, title) in &created_issues {
        let pair = format!("{id} — {title}");
        assert!(
            error.message.contains(&pair),
            "ambiguity error lists the candidate pair {pair:?}: {}",
            error.message
        );
    }
    assert!(
        error.message.contains("exact issue id")
            && error.message.contains("distinctive title substring"),
        "ambiguity error names the correction: {}",
        error.message
    );
    let candidates = error
        .data
        .as_ref()
        .and_then(|data| data.get("candidates"))
        .and_then(serde_json::Value::as_array)
        .expect("ambiguity error carries candidate ids");
    assert_eq!(candidates.len(), 2, "{candidates:?}");
    for (id, _) in &created_issues {
        assert!(
            candidates.iter().any(|value| value == id),
            "candidate ids carry {id}: {candidates:?}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn plan_work_prompt_renders_leaf_parent_guidance() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("plan-work-leaf-parent"), "TEST")?).await;
    let parent = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Parent task"}))),
        )
        .await?;
    assert!(!parent.is_error.unwrap_or(false), "{}", first_text(&parent));
    let parent_id = parent.structured_content.expect("parent created")["id"]
        .as_str()
        .expect("parent id")
        .to_string();
    let child = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Leaf sub-issue",
                "issue_type": "sub-issue",
                "parent": parent_id,
            }))),
        )
        .await?;
    assert!(!child.is_error.unwrap_or(false), "{}", first_text(&child));
    let child_id = child.structured_content.expect("child created")["id"]
        .as_str()
        .expect("child id")
        .to_string();

    let plan = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": child_id}))),
        )
        .await?;
    let text = plan.messages[0]
        .content
        .as_text()
        .expect("plan_work text message")
        .text
        .clone();
    assert!(text.contains("type sub-issue"), "{text}");
    assert!(
        text.contains(&format!(
            "Issue {child_id} has leaf type sub-issue, which cannot parent children"
        )),
        "a leaf parent is called out as unable to parent: {text}"
    );
    assert!(
        text.contains("present the plan without filing child issues"),
        "the leaf parent guidance names the non-filing route: {text}"
    );
    assert!(
        !text.contains("which can parent children"),
        "leaf parent guidance does not claim it can parent: {text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn plan_work_prompt_renders_unconfigured_parent_type_clause() -> anyhow::Result<()> {
    let root = temp_vault("plan-work-unconfigured-parent");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Stale type parent"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let issue_id = created.structured_content.expect("issue created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ntypes:\n  incident: {}\n",
    )?;

    let plan = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": issue_id}))),
        )
        .await?;
    let text = plan.messages[0]
        .content
        .as_text()
        .expect("plan_work text message")
        .text
        .clone();
    assert!(
        text.contains(&format!(
            "Issue {issue_id} has type task, which the vault's type map does not configure"
        )),
        "an unconfigured parent type is called out: {text}"
    );
    assert!(
        text.contains("issue_create rejects an unconfigured parent type"),
        "the unconfigured clause names the create rejection: {text}"
    );
    assert!(
        !text.contains("which can parent children"),
        "an unconfigured parent type must not claim it can parent: {text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn plan_work_prompt_propagates_issue_lookup_failures() -> anyhow::Result<()> {
    let vault_dir = temp_vault("plan-work-lookup-error");
    let (server_handle, client) = spawn_server(Vault::init(&vault_dir, "TEST")?).await;
    let broken = vault_dir.join("issues").join("open").join("broken.md");
    fs::create_dir_all(broken.parent().expect("issues parent")).expect("issues dir");
    fs::write(&broken, "not an issue file").expect("write malformed issue");

    let error = client
        .get_prompt(
            GetPromptRequestParams::new("plan_work")
                .with_arguments(args(&json!({"issue_id": "TEST-0001"}))),
        )
        .await
        .expect_err("a malformed issue file must fail the lookup");
    let ServiceError::McpError(error) = error else {
        panic!("expected McpError, got {error:?}");
    };
    assert!(
        error.message.contains("lookup failed"),
        "lookup errors must propagate: {}",
        error.message
    );
    assert!(
        !error.message.contains("issue not found"),
        "lookup failure must not read as not-found: {}",
        error.message
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tool-generated related/supersedes links — MCP parity
// ---------------------------------------------------------------------------
#[tokio::test]
async fn doc_related_and_supersedes_tools_roundtrip() -> anyhow::Result<()> {
    // The doc-side relationship mutations route
    // through the unified `edit` tool's element ops; the READS stay.
    let root = temp_vault("links-tools");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // Two docs: an anchor and a resolvable peer.
    let anchor = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
                "body": "# Anchor\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n\n## Related\n\n- [seed](https://example.com/seed)\n"
            }))),
        )
        .await?;
    let anchor_id = anchor.structured_content.expect("anchor")["id"]
        .as_str()
        .expect("id")
        .to_string();
    let peer = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Peer",
                "body": "# Peer\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n\n## Related\n\n- [seed](https://example.com/seed)\n"
            }))),
        )
        .await?;
    let peer_id = peer.structured_content.expect("peer")["id"]
        .as_str()
        .expect("id")
        .to_string();

    // related_add: an issue ref (wikilink) and a doc ref (path link).
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Related issue"
            }))),
        )
        .await?;
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("id")
        .to_string();
    let version = mcp_doc_version(&client, &anchor_id).await;
    let added = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add", "issue": issue_id, "label": "related task" }]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let added_details = added.structured_content.expect("added")["elements"][0]["details"]
        .as_array()
        .expect("details")
        .clone();
    assert!(
        added_details[0]
            .as_str()
            .expect("phrase")
            .contains(&format!("- [[{issue_id}|related task]]")),
        "{added_details:?}"
    );
    let version = mcp_doc_version(&client, &anchor_id).await;
    let doc_link = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add", "doc": "docs/knowledge/peer.md" }]),
        false,
    )
    .await?;
    assert!(
        !doc_link.is_error.unwrap_or(false),
        "{}",
        first_text(&doc_link)
    );
    assert!(
        doc_link.structured_content.expect("doc link")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .contains("[Peer](./peer.md)"),
        "label defaults to the target doc's title and the entry is emitted source-relative"
    );

    // elements (related) reports both entries; remove cleans the issue one.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": anchor_id, "view": "related"}))),
        )
        .await?;
    let entries = listed.structured_content.expect("list")["items"]
        .as_array()
        .expect("entries")
        .clone();
    assert_eq!(entries.len(), 3, "seed + issue + doc: {entries:?}");
    assert_eq!(entries[1]["kind"], "wikilink");
    assert_eq!(entries[2]["kind"], "link");
    let version = mcp_doc_version(&client, &anchor_id).await;
    let removed = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_remove", "issue": issue_id }]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    let removed_json = removed.structured_content.expect("removed");
    assert!(
        removed_json["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .starts_with("removed 1 issue entry"),
        "{:?}",
        removed_json["elements"][0]["details"]
    );

    // supersedes_add writes both sides; the reverse edge is a cycle
    // (loud error naming the path).
    let version = mcp_doc_version(&client, &anchor_id).await;
    let sup = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "supersedes_add", "target": peer_id }]),
        false,
    )
    .await?;
    assert!(!sup.is_error.unwrap_or(false), "{}", first_text(&sup));
    let sup_details = sup.structured_content.expect("sup")["elements"][0]["details"]
        .as_array()
        .expect("details")
        .clone();
    assert!(
        sup_details.iter().any(|line| line
            .as_str()
            .expect("line")
            .starts_with(&format!("added supersedes edge {anchor_id} -> {peer_id}"))),
        "{sup_details:?}"
    );
    let listed_peer = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": peer_id, "view": "meta"}))),
        )
        .await?;
    let meta = listed_peer.structured_content.expect("meta");
    let superseded_by = meta["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|field| field["key"] == "superseded_by")
        .unwrap_or_else(|| panic!("the meta inventory carries superseded_by: {meta:?}"));
    assert!(
        superseded_by["value"]
            .as_str()
            .expect("value")
            .contains(&anchor_id),
        "{meta:?}"
    );
    let version = mcp_doc_version(&client, &peer_id).await;
    let cycle = call_edit_elements(
        &client,
        &peer_id,
        &version,
        json!([{ "op": "supersedes_add", "target": anchor_id }]),
        false,
    )
    .await?;
    assert!(cycle.is_error.unwrap_or(false), "cycle must fail");
    let cycle_text = first_text(&cycle);
    assert!(
        cycle_text.contains("cycle") && cycle_text.contains("->"),
        "{cycle_text}"
    );
    // Exactly one target flag is required for related add.
    let version = mcp_doc_version(&client, &anchor_id).await;
    let bad = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add" }]),
        false,
    )
    .await?;
    assert!(bad.is_error.unwrap_or(false), "no target must fail");
    let bad_text = first_text(&bad);
    assert!(
        bad_text.contains("exactly one"),
        "the trio rule names itself: {bad_text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_related_add_never_reports_false_success() -> anyhow::Result<()> {
    // MCP-surface regression: a successful `related_add`
    // op MUST leave the entry in the file — read-back via
    // `elements` (related) and `related_remove` must find it. In the
    // folded seam the report's success is bound to the batch's checked
    // write (the text that persisted is the text the op produced), and
    // the persistence is still verified out-of-band here.
    let root = temp_vault("related-false-success");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let anchor = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
                "body": "# Anchor\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n"
            }))),
        )
        .await?;
    let anchor_id = anchor.structured_content.expect("anchor")["id"]
        .as_str()
        .expect("id")
        .to_string();

    let version = mcp_doc_version(&client, &anchor_id).await;
    let added = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add", "uri": "https://example.com/must-persist" }]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let out_version = added.structured_content.expect("added")["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(out_version, version, "a changed write mints a new token");

    // Read-back: the entry is present in the doc's `## Related`.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": anchor_id, "view": "related"}))),
        )
        .await?;
    let entries = listed.structured_content.expect("list")["items"]
        .as_array()
        .expect("entries")
        .clone();
    assert!(
        entries
            .iter()
            .any(|e| e["target"] == "https://example.com/must-persist"),
        "entry must be listed after a successful add: {entries:?}"
    );

    // Remove finds it.
    let version = mcp_doc_version(&client, &anchor_id).await;
    let removed = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_remove", "uri": "https://example.com/must-persist" }]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    assert!(
        removed.structured_content.expect("removed")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .starts_with("removed 1 uri entry"),
        "remove must find the persisted entry"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_related_add_padded_targets_succeed_trimmed() -> anyhow::Result<()> {
    // Whitespace-padded `doc`/`uri` targets on the
    // `related_add` op must not fail loudly after a successful write.
    // The entry persists trimmed, list shows the trimmed target, and
    // remove finds it.
    let root = temp_vault("related-padded");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let anchor = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
                "body": "# Anchor\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n"
            }))),
        )
        .await?;
    let anchor_id = anchor.structured_content.expect("anchor")["id"]
        .as_str()
        .expect("id")
        .to_string();

    // Padded uri.
    let version = mcp_doc_version(&client, &anchor_id).await;
    let added = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add", "uri": "  https://example.com/padded  " }]),
        false,
    )
    .await?;
    assert!(
        !added.is_error.unwrap_or(false),
        "padded uri add must succeed: {}",
        first_text(&added)
    );
    let added_details = added.structured_content.expect("added")["elements"][0]["details"]
        .as_array()
        .expect("details")
        .clone();
    assert!(
        added_details[0]
            .as_str()
            .expect("phrase")
            .contains("- [https://example.com/padded](https://example.com/padded)"),
        "entry must be written trimmed: {added_details:?}"
    );

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": anchor_id, "view": "related"}))),
        )
        .await?;
    let entries = listed.structured_content.expect("list")["items"]
        .as_array()
        .expect("entries")
        .clone();
    assert!(
        entries
            .iter()
            .any(|e| e["target"] == "https://example.com/padded"),
        "list must show the trimmed entry: {entries:?}"
    );

    // Remove finds it.
    let version = mcp_doc_version(&client, &anchor_id).await;
    let removed = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_remove", "uri": "https://example.com/padded" }]),
        false,
    )
    .await?;
    assert!(
        removed.structured_content.expect("removed")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .starts_with("removed 1 uri entry"),
        "remove must find the trimmed entry"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn related_add_padded_issue_targets_succeed_trimmed() -> anyhow::Result<()> {
    // Whitespace-padded `issue` targets on
    // the `related_add` op — on doc AND issue targets — must not fail
    // loudly after a successful write. The add must succeed, list show
    // the trimmed target, retry with the same padded input not
    // duplicate, and remove (with the trimmed target) find the entry.
    let root = temp_vault("related-padded-issue");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A peer issue whose id the padded target references.
    let peer = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Peer issue"
            }))),
        )
        .await?;
    let peer_id = peer.structured_content.expect("peer")["id"]
        .as_str()
        .expect("id")
        .to_string();

    // --- related_add on a doc with a padded issue target. ---
    let anchor = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Anchor",
                "body": "# Anchor\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n"
            }))),
        )
        .await?;
    let anchor_id = anchor.structured_content.expect("anchor")["id"]
        .as_str()
        .expect("id")
        .to_string();

    let version = mcp_doc_version(&client, &anchor_id).await;
    let added = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add", "issue": format!("  {peer_id}  ") }]),
        false,
    )
    .await?;
    assert!(
        !added.is_error.unwrap_or(false),
        "padded issue add on doc must succeed: {}",
        first_text(&added)
    );
    let added_details = added.structured_content.expect("added")["elements"][0]["details"]
        .as_array()
        .expect("details")
        .clone();
    assert!(
        added_details[0]
            .as_str()
            .expect("phrase")
            .contains(&format!("- [[{peer_id}]]")),
        "entry must be written trimmed: {added_details:?}"
    );

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": anchor_id, "view": "related"}))),
        )
        .await?;
    let entries = listed.structured_content.expect("list")["items"]
        .as_array()
        .expect("entries")
        .clone();
    assert!(
        entries.iter().any(|e| e["target"] == peer_id),
        "list must show the trimmed entry: {entries:?}"
    );

    // Retry with the same padded input: no duplicate.
    let version = mcp_doc_version(&client, &anchor_id).await;
    let retried = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_add", "issue": format!("  {peer_id}  ") }]),
        false,
    )
    .await?;
    assert!(
        !retried.is_error.unwrap_or(false),
        "padded issue retry on doc must succeed (idempotent): {}",
        first_text(&retried)
    );
    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": anchor_id, "view": "related"}))),
        )
        .await?;
    let entries = listed.structured_content.expect("list")["items"]
        .as_array()
        .expect("entries")
        .clone();
    assert_eq!(
        entries.iter().filter(|e| e["target"] == peer_id).count(),
        1,
        "retry must not duplicate the entry: {entries:?}"
    );

    // Remove finds the trimmed entry.
    let version = mcp_doc_version(&client, &anchor_id).await;
    let removed = call_edit_elements(
        &client,
        &anchor_id,
        &version,
        json!([{ "op": "related_remove", "issue": peer_id }]),
        false,
    )
    .await?;
    assert!(
        removed.structured_content.expect("removed")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .starts_with("removed 1 issue entry"),
        "remove must find the trimmed entry"
    );

    // --- related_add on an issue with a padded issue target. ---
    let second = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Anchor issue"
            }))),
        )
        .await?;
    let issue_id = second.structured_content.expect("issue")["id"]
        .as_str()
        .expect("id")
        .to_string();

    let version = mcp_issue_version(&client, &issue_id).await;
    let added = call_edit_elements(
        &client,
        &issue_id,
        &version,
        json!([{ "op": "related_add", "issue": format!("  {peer_id}  ") }]),
        false,
    )
    .await?;
    assert!(
        !added.is_error.unwrap_or(false),
        "padded issue add on issue must succeed: {}",
        first_text(&added)
    );
    assert!(
        added.structured_content.expect("added")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .contains(&format!("- [[{peer_id}]]")),
        "entry must be written trimmed"
    );

    let listed = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": issue_id, "view": "related"}))),
        )
        .await?;
    let entries = listed.structured_content.expect("list")["items"]
        .as_array()
        .expect("entries")
        .clone();
    assert!(
        entries.iter().any(|e| e["target"] == peer_id),
        "list must show the trimmed entry: {entries:?}"
    );

    let version = mcp_issue_version(&client, &issue_id).await;
    let removed = call_edit_elements(
        &client,
        &issue_id,
        &version,
        json!([{ "op": "related_remove", "issue": peer_id }]),
        false,
    )
    .await?;
    assert!(
        removed.structured_content.expect("removed")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .starts_with("removed 1 issue entry"),
        "remove must find the trimmed entry"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_related_and_supersedes_tools_mirror_doc_side() -> anyhow::Result<()> {
    // The issue-side relationship mutations route
    // through the same unified `edit` element ops (the batch target is
    // the issue); the READS stay.
    let root = temp_vault("issue-links-tools");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let first = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "First"
            }))),
        )
        .await?;
    let first_id = first.structured_content.expect("first")["id"]
        .as_str()
        .expect("id")
        .to_string();
    let second = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Second"
            }))),
        )
        .await?;
    let second_id = second.structured_content.expect("second")["id"]
        .as_str()
        .expect("id")
        .to_string();

    // Self-links are rejected on the issue side too (the id-based
    // check at the constructor).
    let version = mcp_issue_version(&client, &first_id).await;
    let self_link = call_edit_elements(
        &client,
        &first_id,
        &version,
        json!([{ "op": "related_add", "issue": first_id }]),
        false,
    )
    .await?;
    assert!(self_link.is_error.unwrap_or(false), "self-link must fail");
    assert!(
        first_text(&self_link).contains("self"),
        "{}",
        first_text(&self_link)
    );

    let version = mcp_issue_version(&client, &first_id).await;
    let added = call_edit_elements(
        &client,
        &first_id,
        &version,
        json!([{ "op": "related_add", "issue": second_id, "label": "twin" }]),
        false,
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    assert!(
        added.structured_content.expect("added")["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .contains(&format!("- [[{second_id}|twin]]")),
        "entry echoed in the report details"
    );

    let version = mcp_issue_version(&client, &first_id).await;
    let sup = call_edit_elements(
        &client,
        &first_id,
        &version,
        json!([{ "op": "supersedes_add", "target": second_id }]),
        false,
    )
    .await?;
    assert!(!sup.is_error.unwrap_or(false), "{}", first_text(&sup));
    let sup_details = sup.structured_content.expect("sup")["elements"][0]["details"]
        .as_array()
        .expect("details")
        .clone();
    assert!(
        sup_details.iter().any(|line| line
            .as_str()
            .expect("line")
            .starts_with(&format!("added supersedes edge {first_id} -> {second_id}"))),
        "{sup_details:?}"
    );
    let second_list = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": second_id, "view": "meta"}))),
        )
        .await?;
    let meta = second_list.structured_content.expect("meta");
    let superseded_by = meta["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|field| field["key"] == "superseded_by")
        .unwrap_or_else(|| panic!("the meta inventory carries superseded_by: {meta:?}"));
    assert!(
        superseded_by["value"]
            .as_str()
            .expect("value")
            .contains(&first_id),
        "{meta:?}"
    );

    // Removing the edge cleans both sides.
    let version = mcp_issue_version(&client, &first_id).await;
    let removed = call_edit_elements(
        &client,
        &first_id,
        &version,
        json!([{ "op": "supersedes_remove", "target": second_id }]),
        false,
    )
    .await?;
    assert!(
        !removed.is_error.unwrap_or(false),
        "{}",
        first_text(&removed)
    );
    let removed_json = removed.structured_content.expect("removed");
    assert!(
        removed_json["elements"][0]["details"][0]
            .as_str()
            .expect("phrase")
            .starts_with("removed supersedes edge"),
        "{:?}",
        removed_json["elements"][0]["details"]
    );
    let listed = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": first_id, "view": "meta"}))),
        )
        .await?;
    let meta = listed.structured_content.expect("meta");
    let supersedes = meta["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|field| field["key"] == "supersedes");
    if let Some(field) = supersedes {
        let value = field["value"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_string();
        assert!(
            value.is_empty() || value == "[]",
            "the emptied edge list stays empty in the inventory: {meta:?}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Issue types + hierarchy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn issue_create_accepts_type_and_parent_with_hierarchy_fields() -> anyhow::Result<()> {
    let root = temp_vault("issue-type-parent");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A default-type parent.
    let parent = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Big epic"}))),
        )
        .await?;
    let parent_json = parent
        .structured_content
        .as_ref()
        .expect("structured content");
    let parent_id = parent_json["id"].as_str().expect("issue id").to_string();
    assert_eq!(parent_json["type"], "task");

    // A bug-type child linked to the parent.
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "NFS bug",
                "issue_type": "bug",
                "parent": parent_id
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    assert_eq!(created_json["type"], "bug");
    assert_eq!(created_json["parent"], parent_id);
    assert_eq!(created_json["child_count"], 0);

    // The parent's summary now shows the child count.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    let listed_json = listed.structured_content.expect("structured content");
    let issues = listed_json["issues"].as_array().expect("issues array");
    let parent_json = issues
        .iter()
        .find(|issue| issue["id"] == parent_id)
        .expect("parent in list");
    assert_eq!(parent_json["child_count"], 1);
    assert_eq!(parent_json["parent"], serde_json::Value::Null);

    // The frontmatter carries type + parent.
    let vault = Vault::discover(&root).expect("discover vault");
    let parent_path =
        nask_core::issue::find_issue_path(&vault, &parent_id).expect("find parent issue path");
    let file = fs::read_to_string(&parent_path)?;
    assert!(file.contains("type: \"task\""), "{file}");
    let child_files: Vec<_> = fs::read_dir(root.join("issues/open"))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    let child_file = child_files
        .iter()
        .find(|path| {
            fs::read_to_string(path)
                .is_ok_and(|text| text.contains(&format!("parent: \"{parent_id}\"")))
        })
        .expect("child file with parent link");
    assert!(
        fs::read_to_string(child_file)?.contains("type: \"bug\""),
        "{child_file:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_unknown_type_errors_listing_valid_types() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-bad-type"), "TEST")?).await;
    let result = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "X",
                "issue_type": "bogus"
            }))),
        )
        .await?;
    assert!(result.is_error.unwrap_or(false), "unknown type must fail");
    let error = first_text(&result);
    assert!(error.contains("unknown issue type"), "{error}");
    assert!(error.contains("task"), "valid types listed: {error}");
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_rejects_leaf_parent() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-leaf-parent"), "TEST")?).await;
    // Leaf types need a parent themselves, so the leaf is created under a
    // plain task.
    let parent = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Parent"}))),
        )
        .await?;
    let parent_id = parent.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let leaf = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Leaf",
                "issue_type": "sub-issue",
                "parent": parent_id
            }))),
        )
        .await?;
    let leaf_id = leaf.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let result = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "X",
                "parent": leaf_id
            }))),
        )
        .await?;
    assert!(result.is_error.unwrap_or(false), "leaf parent must fail");
    assert!(
        first_text(&result).contains("leaf type"),
        "{}",
        first_text(&result)
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_reparents_clears_and_rejects_cycles() -> anyhow::Result<()> {
    // MCP parity for `issue update --parent` — the wire
    // `parent` arg reparents, an empty string clears, and the validations
    // (cycle, missing parent) reject loudly.
    let root = temp_vault("issue-reparent");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // An epic parent and a plain task child.
    let epic = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Epic", "issue_type": "epic"}))),
        )
        .await?;
    assert!(!epic.is_error.unwrap_or(false), "{}", first_text(&epic));
    let epic_id = epic.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let child = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Child"}))),
        )
        .await?;
    let child_id = child.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Reparent through the wire's `parent` arg.
    let version = mcp_issue_version(&client, &child_id).await;
    let updated = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "expect_version": version,
                "parent": epic_id,
            }))),
        )
        .await?;
    assert!(
        !updated.is_error.unwrap_or(false),
        "{}",
        first_text(&updated)
    );
    let updated_json = updated.structured_content.expect("structured content");
    assert_eq!(updated_json["parent"], epic_id);
    assert_eq!(
        updated_json["status"], "open",
        "reparent must not touch status"
    );

    // An empty string clears the edge (`--parent ""` parity).
    let version = mcp_issue_version(&client, &child_id).await;
    let cleared = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "expect_version": version,
                "parent": "",
            }))),
        )
        .await?;
    assert!(
        !cleared.is_error.unwrap_or(false),
        "{}",
        first_text(&cleared)
    );
    assert_eq!(
        cleared.structured_content.expect("structured content")["parent"],
        serde_json::Value::Null
    );

    // A child under `child` makes a reparent to it a cycle.
    let grandchild = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Grandchild",
                "parent": child_id,
            }))),
        )
        .await?;
    let grandchild_id = grandchild.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let version = mcp_issue_version(&client, &child_id).await;
    let cycle = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "expect_version": version,
                "parent": grandchild_id,
            }))),
        )
        .await?;
    assert!(cycle.is_error.unwrap_or(false), "cycle must fail");
    assert!(
        first_text(&cycle).contains("cycle"),
        "{}",
        first_text(&cycle)
    );

    // A missing parent is a loud rejection naming the id.
    let version = mcp_issue_version(&client, &child_id).await;
    let missing = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "expect_version": version,
                "parent": "TEST-nope",
            }))),
        )
        .await?;
    assert!(
        missing.is_error.unwrap_or(false),
        "missing parent must fail"
    );
    assert!(
        first_text(&missing).contains("parent issue not found"),
        "{}",
        first_text(&missing)
    );

    // Alias id forms resolve to the canonical id — a
    // `.md` self-edge is rejected, a `.md` parent persists canonically.
    let version = mcp_issue_version(&client, &child_id).await;
    let alias_self = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "expect_version": version,
                "parent": format!("{child_id}.md"),
            }))),
        )
        .await?;
    assert!(alias_self.is_error.unwrap_or(false), "alias self must fail");
    assert!(
        first_text(&alias_self).contains("own parent"),
        "{}",
        first_text(&alias_self)
    );

    let version = mcp_issue_version(&client, &child_id).await;
    let alias_parent = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "expect_version": version,
                "parent": format!("{epic_id}.md"),
            }))),
        )
        .await?;
    assert!(
        !alias_parent.is_error.unwrap_or(false),
        "{}",
        first_text(&alias_parent)
    );
    assert_eq!(
        alias_parent.structured_content.expect("structured content")["parent"],
        epic_id
    );

    // A leaf-type issue's parent may not be cleared (leaf
    // types require a parent); the wire rejects it with the remedy.
    let leaf = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Leaf",
                "issue_type": "sub-issue",
                "parent": child_id,
            }))),
        )
        .await?;
    let leaf_id = leaf.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let version = mcp_issue_version(&client, &leaf_id).await;
    let leaf_clear = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": leaf_id,
                "expect_version": version,
                "parent": "",
            }))),
        )
        .await?;
    assert!(leaf_clear.is_error.unwrap_or(false), "leaf clear must fail");
    let leaf_error = first_text(&leaf_clear);
    assert!(leaf_error.contains("cannot clear"), "{leaf_error}");
    assert!(leaf_error.contains("sub-issue"), "{leaf_error}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_update_type_change_revalidates_status() -> anyhow::Result<()> {
    let root = temp_vault("issue-type-move");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    // A custom machine: `epic` cannot hold `open`.
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\nstatus_fsm: true\nstatus_custom: review\nstatus_sequence: open,in_progress,review,closed\nstatus_exit_rules: 'review:closed,open'\ntypes:\n  task: {}\n  epic:\n    initial: in_progress\n    sequence: in_progress,review,closed\n    exit_rules: 'review:closed'\n    done_when_children_done: true\n",
    )?;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Move me"}))),
        )
        .await?;
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // open is not reachable in epic's machine: rejected with targets.
    let version = mcp_issue_version(&client, &id).await;
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "issue_type": "epic"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(rejected.is_error.unwrap_or(false), "must be rejected");
    let error = first_text(&rejected);
    assert!(error.contains("type change rejected"), "{error}");
    assert!(error.contains("in_progress"), "{error}");
    assert!(error.contains("allowed targets"), "{error}");

    // Move to in_progress first, then the type change succeeds and the
    // summary reflects the new type.
    let version = mcp_issue_version(&client, &id).await;
    let step = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "status": "in_progress"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    let version = mcp_issue_version(&client, &id).await;
    let changed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "issue_type": "epic"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !changed.is_error.unwrap_or(false),
        "{}",
        first_text(&changed)
    );
    let changed_json = changed.structured_content.expect("structured content");
    assert_eq!(changed_json["type"], "epic");
    assert_eq!(changed_json["status"], "in_progress");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn list_kind_issue_summaries_include_progress() -> anyhow::Result<()> {
    let root = temp_vault("issue-progress");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\nstatus_fsm: true\nstatus_custom: review\nstatus_sequence: open,in_progress,review,closed\nstatus_exit_rules: 'review:closed,open'\ntypes:\n  task: {}\n  epic:\n    done_when_children_done: true\n",
    )?;

    let epic = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Epic",
                "issue_type": "epic"
            }))),
        )
        .await?;
    let epic_id = epic.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let child = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Child",
                "parent": epic_id
            }))),
        )
        .await?;
    let child_id = child.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Close the child via the per-type machine (task inherits the
    // configured flat machine: open -> in_progress -> review -> closed).
    for status in ["in_progress", "review"] {
        let version = mcp_issue_version(&client, &child_id).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                                    "id": child_id,
                                    "status": status
                                ,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }
    let version = mcp_issue_version(&client, &child_id).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": child_id,
                            "close": "done"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));

    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    let listed_json = listed.structured_content.expect("structured content");
    let issues = listed_json["issues"].as_array().expect("issues array");
    let epic_json = issues
        .iter()
        .find(|issue| issue["id"] == epic_id)
        .expect("epic in list");
    assert_eq!(epic_json["child_count"], 1);
    assert_eq!(epic_json["progress"]["done"], 1);
    assert_eq!(epic_json["progress"]["total"], 1);
    // The closed child is archived: it leaves the display
    // list but still resolves by id.
    assert!(
        issues.iter().all(|issue| issue["id"] != child_id),
        "archived issues stay out of the display list"
    );
    let child_read = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": child_id, "view": "subtask"}))),
        )
        .await?;
    assert!(
        !child_read.is_error.unwrap_or(false),
        "archived issue still resolves: {}",
        first_text(&child_read)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `list` tool's `parent` filter enumerates one parent's live
/// children in a single call: an unknown parent value is an EMPTY result
/// (filter semantics, never an error), a childless parent yields empty,
/// and the filter composes with `status`. The parameter is issue-side
/// only — a `kind: doc` call rejects it loudly, never silently ignoring
/// it.
#[tokio::test]
async fn list_kind_issue_parent_filter_enumerates_children() -> anyhow::Result<()> {
    let root = temp_vault("issue-parent-filter");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let epic = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "An epic",
                "issue_type": "epic"
            }))),
        )
        .await?;
    assert!(!epic.is_error.unwrap_or(false), "{}", first_text(&epic));
    let epic_id = epic.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let child = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "A child",
                "parent": epic_id
            }))),
        )
        .await?;
    assert!(!child.is_error.unwrap_or(false), "{}", first_text(&child));
    let child_id = child.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let unrelated = create_issue(&client, "Unrelated", "Unrelated body").await?;

    // The filter returns exactly the epic's children.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({
                "kind": "issue",
                "parent": epic_id
            }))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let issues = listed.structured_content.expect("structured content")["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id").to_string())
        .collect::<Vec<_>>();
    assert_eq!(issues, [child_id.as_str()], "exactly the epic's children");

    // An unknown parent value is an empty result, not an error.
    let unknown = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({
                "kind": "issue",
                "parent": "TEST-zzzz"
            }))),
        )
        .await?;
    assert!(
        !unknown.is_error.unwrap_or(false),
        "unknown parent must not error: {}",
        first_text(&unknown)
    );
    assert!(
        unknown.structured_content.expect("structured content")["issues"]
            .as_array()
            .expect("issues array")
            .is_empty(),
        "an unknown parent yields an empty list"
    );

    // A childless parent yields an empty result too.
    let childless = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({
                "kind": "issue",
                "parent": child_id
            }))),
        )
        .await?;
    assert!(
        !childless.is_error.unwrap_or(false),
        "{}",
        first_text(&childless)
    );
    assert!(
        childless.structured_content.expect("structured content")["issues"]
            .as_array()
            .expect("issues array")
            .is_empty(),
        "a childless parent yields an empty list"
    );

    // Composes with the status filter (intersection, not either alone).
    let version = mcp_issue_version(&client, &child_id).await;
    let moved = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": child_id,
                "status": "in_progress",
                "expect_version": version
            }))),
        )
        .await?;
    assert!(!moved.is_error.unwrap_or(false), "{}", first_text(&moved));
    let composed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({
                "kind": "issue",
                "parent": epic_id,
                "status": "in_progress"
            }))),
        )
        .await?;
    assert!(
        !composed.is_error.unwrap_or(false),
        "{}",
        first_text(&composed)
    );
    let composed_ids = composed.structured_content.expect("structured content")["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id").to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        composed_ids,
        [child_id.as_str()],
        "parent composes with status (intersection)"
    );

    // Without the parameter the listing is unchanged.
    let all = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    let all_ids = all.structured_content.expect("structured content")["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id").to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        all_ids.len(),
        3,
        "no parent filter lists the whole corpus: {all_ids:?}"
    );
    assert!(all_ids.contains(&epic_id) && all_ids.contains(&unrelated));

    // The parameter is issue-side only: a doc listing rejects it loudly.
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({
                "kind": "doc",
                "parent": epic_id
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "parent on kind=doc must be rejected: {}",
        first_text(&rejected)
    );
    assert!(
        first_text(&rejected).contains("parent"),
        "the rejection names the parameter: {}",
        first_text(&rejected)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Every CLI leaf command is accounted for (mapped or explicitly CLI-only),
/// every MCP tool is accounted for (mapped or explicitly MCP-only), and the
/// two sets are joined 1:1 by the [`PARITY`] table.
#[test]
fn parity_cli_commands_and_mcp_tools_match() {
    let cli_leaves: std::collections::BTreeSet<Vec<String>> =
        nask::command_tree().into_iter().collect();

    let mapped_cli: std::collections::BTreeSet<Vec<String>> = PARITY
        .iter()
        .map(|(cli, _tool)| cli.iter().map(|part| (*part).to_string()).collect())
        .collect();
    let mapped_tools: std::collections::BTreeSet<&str> =
        PARITY.iter().map(|(_cli, tool)| *tool).collect();
    let cli_only: std::collections::BTreeSet<Vec<String>> = nask_mcp::CLI_ONLY
        .iter()
        .map(|path| path.iter().map(|part| (*part).to_string()).collect())
        .collect();

    // No duplicate CLI paths or tool names in the table.
    assert_eq!(
        mapped_cli.len(),
        PARITY.len(),
        "duplicate CLI path in PARITY"
    );
    assert_eq!(
        mapped_tools.len(),
        PARITY.len(),
        "duplicate tool name in PARITY"
    );

    // The table plus the documented exclusions cover exactly the CLI tree.
    let expected_cli: std::collections::BTreeSet<Vec<String>> =
        mapped_cli.union(&cli_only).cloned().collect();
    assert_eq!(
        expected_cli, cli_leaves,
        "CLI tree and PARITY table drifted apart",
    );

    // The table plus the documented exclusions cover exactly the tool set.
    let tool_names: std::collections::BTreeSet<String> = NaskServer::tool_router()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let expected_tools: std::collections::BTreeSet<String> = mapped_tools
        .into_iter()
        .map(str::to_string)
        .chain(nask_mcp::MCP_ONLY.iter().map(|name| (*name).to_string()))
        .collect();
    assert_eq!(
        tool_names, expected_tools,
        "MCP tool set and PARITY table drifted apart",
    );
}

/// Two concurrent `doc_codeblock_edit` calls on different blocks of the
/// same doc must NOT lose either edit. With mandatory caller-version
/// tokens, concurrent edits that pass the SAME version will serialize
/// at the lock but only the first writer's token survives — the second
/// is rejected as stale. That IS the contract: stale-overwrite is
/// rejected, no silent lost update. The
/// agent pattern that keeps both edits is read → edit → on-stale
/// re-read → edit again. This test exercises that pattern and asserts
/// both edits persist in the final file. A large doc widens the
/// read-modify-write window so the race actually manifests on a
/// multi-thread runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_doc_codeblock_edits_both_persist() -> anyhow::Result<()> {
    async fn edit_with_retry(
        client: &Client,
        id: &str,
        index: usize,
        content: &str,
    ) -> anyhow::Result<String> {
        let mut version = read_version(client, id).await?;
        for attempt in 0..3 {
            let result = call_edit_elements(
                client,
                id,
                &version,
                json!([{"op": "codeblock_edit", "index": index, "content": content}]),
                false,
            )
            .await?;
            if !result.is_error.unwrap_or(false) {
                let payload = result.structured_content.expect("edit");
                return Ok(payload["version"].as_str().expect("version").to_string());
            }
            // Stale: re-read and retry. The contract is that every
            // read advances the agent's notion of the file's bytes.
            assert!(
                attempt < 2,
                "edit must succeed within 3 attempts (stale-after-retry would be a bug): {}",
                first_text(&result)
            );
            version = read_version(client, id).await?;
        }
        unreachable!("retry loop");
    }

    let root = temp_vault("concurrent-edits");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A doc with two target blocks followed by enough filler to widen
    // the read-modify-write window (block 1 = rust, block 2 = mermaid).
    let filler = "lorem ipsum dolor sit amet consectetur adipiscing elit\n".repeat(3000);
    let body = format!(
        "# Concurrency\n\n```rust\nfn main() {{\n    println!(\"one\");\n}}\n```\n\n```mermaid\ngraph LR\n    A --> B\n```\n\n{filler}"
    );
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Concurrency",
                "body": body,
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // Helper: edit with stale-retry. Mandatory-version wrappers reject
    // a stale token; the agent reads again and re-applies. The helper
    // returns the new version on success.

    let (v1, v2) = tokio::join!(
        edit_with_retry(&client, &id, 1, "fn edited_one() {}\n"),
        edit_with_retry(&client, &id, 2, "graph TD\n    A --> C\n"),
    );
    let _v1 = v1.expect("edit 1");
    let _v2 = v2.expect("edit 2");

    // Both edits must have landed — no lost update.
    let file = fs::read_to_string(doc_path(&root, "concurrency"))?;
    assert!(
        file.contains("fn edited_one() {}"),
        "edit 1 was lost: {file}"
    );
    assert!(file.contains("A --> C"), "edit 2 was lost: {file}");

    teardown(server_handle, client).await;
    Ok(())
}

/// Changing an issue with children to a leaf type must be rejected by the
/// MCP `issue_update` tool too: `set_type_checked` re-validates the
/// status but not the hierarchy, so the type change must not land and
/// leave an inconsistent tree for doctor to catch.
#[tokio::test]
async fn issue_update_rejects_leaf_type_change_with_children() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-leaf-change"), "TEST")?).await;

    let parent = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Parent"}))),
        )
        .await?;
    assert!(!parent.is_error.unwrap_or(false), "{}", first_text(&parent));
    let parent_id = parent.structured_content.expect("parent")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    let child = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Child",
                "parent": parent_id
            }))),
        )
        .await?;
    assert!(!child.is_error.unwrap_or(false), "{}", first_text(&child));

    // Changing the parent (1 child) to the leaf sub-issue type must fail.
    let version = mcp_issue_version(&client, &parent_id).await;
    let changed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": parent_id,
                            "issue_type": "sub-issue"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        changed.is_error.unwrap_or(false),
        "leaf type change with children must fail: {}",
        first_text(&changed)
    );
    let err = first_text(&changed);
    assert!(err.contains("cannot change type to sub-issue"), "{err}");
    assert!(err.contains("1 child(ren)"), "{err}");

    teardown(server_handle, client).await;
    Ok(())
}

/// Unknown tool arguments must be rejected, not silently ignored — a
/// dropped typo'd arg would let the tool run anyway, so an agent could
/// not tell the mutation did not apply.
#[tokio::test]
async fn unknown_tool_arguments_are_rejected() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("unknown-args"), "TEST")?).await;

    let bogus = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "x", "bogus_field": true}))),
        )
        .await?;
    assert!(
        bogus.is_error.unwrap_or(false),
        "unknown argument must fail: {}",
        first_text(&bogus)
    );
    assert!(
        first_text(&bogus).contains("bogus_field"),
        "error must name the unknown field: {}",
        first_text(&bogus)
    );

    // The string-or-list label fields still deserialize (deny_unknown_fields
    // must not break the custom deserializer).
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Labels"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let version = mcp_issue_version(&client, &id).await;
    let labelled = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                            "id": id,
                            "label": ["a", "b"],
                            "remove_label": "a"
                        ,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !labelled.is_error.unwrap_or(false),
        "string-or-list labels must still work: {}",
        first_text(&labelled)
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Nested scoped query + doc links
// ---------------------------------------------------------------------------

/// Create a doc with a body and return its frontmatter id.
async fn create_doc(
    client: &Client,
    doc_type: &str,
    title: &str,
    body: &str,
) -> anyhow::Result<String> {
    let created = bounded_call(
        "create_doc",
        client,
        CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": doc_type,
            "title": title,
            "body": body,
        }))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "doc_create {title}: {}",
        first_text(&created)
    );
    Ok(created
        .structured_content
        .as_ref()
        .expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string())
}

/// Create an issue and return its id.
async fn create_issue(client: &Client, title: &str, body: &str) -> anyhow::Result<String> {
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": title,
                "body": body,
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "issue_create {title}: {}",
        first_text(&created)
    );
    Ok(created
        .structured_content
        .as_ref()
        .expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string())
}

/// The `search` tool's `scope` param carries the
/// retired `doc_query`/`issue_query` semantics field-for-field — same
/// result shape (`hits` of the same record), same limit, same empty-query
/// behavior, only the corpus differs. `all` (the default) spans the
/// whole vault.
#[tokio::test]
async fn search_scope_routes_docs_issues_and_all() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("scoped-query"), "TEST")?).await;
    create_doc(&client, "doc", "Doc Alpha", "banana transport").await?;
    create_issue(&client, "Issue Alpha", "banana transport").await?;

    // scope=issues sees only the issue.
    let issues = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "banana", "limit": 10, "scope": "issues"}),
        )))
        .await?;
    assert!(!issues.is_error.unwrap_or(false), "{}", first_text(&issues));
    let issues_json = issues.structured_content.expect("structured content");
    let issue_hits = issues_json["hits"].as_array().expect("hits array");
    assert_eq!(issue_hits.len(), 1, "{issues_json}");
    assert_eq!(issue_hits[0]["title"], "Issue Alpha");
    assert_eq!(issue_hits[0]["doc_type"], "issue");

    // scope=docs sees only the doc.
    let docs = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "banana", "limit": 10, "scope": "docs"}),
        )))
        .await?;
    assert!(!docs.is_error.unwrap_or(false), "{}", first_text(&docs));
    let docs_json = docs.structured_content.expect("structured content");
    let doc_hits = docs_json["hits"].as_array().expect("hits array");
    assert_eq!(doc_hits.len(), 1, "{docs_json}");
    assert_eq!(doc_hits[0]["title"], "Doc Alpha");
    assert_eq!(doc_hits[0]["doc_type"], "doc");

    // Omitted scope defaults to all: both hits come back (the retired
    // tools' corpora stay reachable and the whole-vault default keeps
    // `search`'s pre-fold semantics).
    let all = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "banana", "limit": 10}))),
        )
        .await?;
    assert!(!all.is_error.unwrap_or(false), "{}", first_text(&all));
    let all_json = all.structured_content.expect("structured content");
    let all_hits = all_json["hits"].as_array().expect("hits array");
    assert_eq!(all_hits.len(), 2, "{all_json}");

    // scope=all is explicit and identical to the default.
    let explicit_all = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "banana", "limit": 10, "scope": "all"}),
        )))
        .await?;
    let explicit_json = explicit_all.structured_content.expect("structured content");
    assert_eq!(
        explicit_json["hits"].as_array().expect("hits array").len(),
        2,
        "{explicit_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `code:` member-matches the multi-valued `codeblock_langs`
/// field on the wire — a doc with two fenced languages is reachable by
/// each language individually (the joined-string storage made both
/// miss).
#[tokio::test]
async fn search_code_member_matches_multi_lang_doc() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("code-member-match"), "TEST")?).await;
    create_doc(
        &client,
        "doc",
        "Polyglot",
        "# Polyglot\n\n```rust\nfn main() {}\n```\n\n```python\nprint('hi')\n```\n",
    )
    .await?;

    for lang in ["rust", "python"] {
        let result = bounded_call(
            "search_code_member_matches_multi_lang_doc/member-match",
            &client,
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": format!("code:{lang}"), "limit": 10}))),
        )
        .await?;
        assert!(
            !result.is_error.unwrap_or(false),
            "code:{lang}: {}",
            first_text(&result)
        );
        let hits = result.structured_content.expect("structured content")["hits"]
            .as_array()
            .expect("hits array")
            .clone();
        assert_eq!(
            hits.len(),
            1,
            "code:{lang} must hit the polyglot doc: {hits:?}"
        );
        assert_eq!(hits[0]["title"], "Polyglot");
    }

    // An absent language matches nothing (not an error).
    let result = bounded_call(
        "search_code_member_matches_multi_lang_doc/absent-lang",
        &client,
        CallToolRequestParams::new("search")
            .with_arguments(args(&json!({"query": "code:go", "limit": 10}))),
    )
    .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let hits = result.structured_content.expect("structured content")["hits"]
        .as_array()
        .expect("hits array")
        .clone();
    assert!(hits.is_empty(), "{hits:?}");

    teardown(server_handle, client).await;
    Ok(())
}

/// An unknown `scope` value is rejected loudly —
/// the enum is the scope discriminator and a typo must never silently
/// widen to the whole vault.
#[tokio::test]
async fn search_rejects_invalid_scope() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("search-scope-bogus"), "TEST")?).await;
    let result = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "anything", "scope": "bogus"}))),
        )
        .await;
    match result {
        Err(_) => {}
        Ok(result) => {
            assert!(
                result.is_error.unwrap_or(false),
                "invalid scope must be rejected, got: {}",
                first_text(&result)
            );
        }
    }
    teardown(server_handle, client).await;
    Ok(())
}

/// The retired query pair is absent from
/// the registry and unroutable at the protocol level.
#[tokio::test]
async fn retired_query_pair_deleted_and_unroutable() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("query-pair-retired"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for retired in ["doc_query", "issue_query"] {
        assert!(
            !names.contains(&retired),
            "{retired} must be gone from the registry: {names:?}"
        );
        let result = client.call_tool(CallToolRequestParams::new(retired)).await;
        match result {
            Err(_) => {}
            Ok(result) => {
                assert!(
                    result.is_error.unwrap_or(false),
                    "calling the retired {retired} tool must fail"
                );
            }
        }
    }
    teardown(server_handle, client).await;
    Ok(())
}

/// The view matrix over the ONE `read` tool. The
/// views on a doc (default = full); issue targets read at full and
/// serve `meta` (identity + raw frontmatter inventory), `section`, and
/// `links` through the same canonical resolution the doc serves; `table`
/// fails on content, never on kind; `toc` refuses with its recorded
/// reason only; every view payload carries its `view` discriminator and
/// (where the view serves one) the version token.
#[tokio::test]
async fn read_view_matrix_serves_doc_and_issue_targets() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("read-view-matrix"), "TEST")?).await;

    // A doc with frontmatter, a nested section, a table, and a link.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Views",
                "body": "# Views\n\n## Alpha\n\nalpha\n\n### Nested\n\nnested\n\n## Data\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n| b | 2 |\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // full (explicit) and full (default) agree on shape. The second
    // read of an unchanged body serves the typed file_unchanged stub
    // with the same version token — hash-keyed identity.
    let mut first_version = String::new();
    for (index, args_value) in [
        json!({"target": doc_id}),
        json!({"target": doc_id, "view": "full"}),
    ]
    .into_iter()
    .enumerate()
    {
        let read = client
            .call_tool(CallToolRequestParams::new("read").with_arguments(args(&args_value)))
            .await?;
        assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
        let json = read.structured_content.expect("full view");
        let version = json["version"].as_str().unwrap_or_default().to_string();
        if index == 0 {
            assert_eq!(json["view"], "full", "{json}");
            assert!(
                json.get("mode").is_none(),
                "the constant mode is omitted: {json}"
            );
            assert!(
                json.get("metrics").is_none(),
                "read metrics are omitted: {json}"
            );
            assert!(
                json.get("range").is_none(),
                "an absent range is omitted: {json}"
            );
            first_version = version.clone();
        } else {
            assert_eq!(json["view"], "file_unchanged", "{json}");
            assert_eq!(json["unchanged"], true);
            assert_eq!(&version, &first_version, "the stub carries the same hash");
        }
        assert!(version.starts_with("sha256:"));
    }

    // meta: metadata + inventory + version.
    let meta = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": doc_id, "view": "meta"}))),
        )
        .await?;
    assert!(!meta.is_error.unwrap_or(false), "{}", first_text(&meta));
    let meta_json = meta.structured_content.expect("meta view");
    assert_eq!(meta_json["view"], "meta");
    assert_eq!(meta_json["doc_type"], "doc");
    assert_eq!(meta_json["title"], "Views");
    let keys: Vec<String> = meta_json["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|field| field["key"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        keys.contains(&"id".to_string()) && keys.contains(&"title".to_string()),
        "{keys:?}"
    );

    // section: root-anchored path, children included.
    let section = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id, "view": "section", "section": ["Views", "Alpha"]
            }))),
        )
        .await?;
    assert!(
        !section.is_error.unwrap_or(false),
        "{}",
        first_text(&section)
    );
    let section_json = section.structured_content.expect("section view");
    assert_eq!(section_json["view"], "section");
    assert!(
        section_json["content"]
            .as_str()
            .unwrap_or_default()
            .contains("### Nested"),
        "{section_json}"
    );

    // table: header + rows, and the rows range slices data rows.
    let table = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id, "view": "table", "section": ["Views", "Data"]
            }))),
        )
        .await?;
    assert!(!table.is_error.unwrap_or(false), "{}", first_text(&table));
    let table_json = table.structured_content.expect("table view");
    assert_eq!(table_json["view"], "table");
    assert_eq!(table_json["header"], json!(["Name", "Qty"]));
    assert_eq!(table_json["rows"], json!([["a", "1"], ["b", "2"]]));
    let sliced = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id, "view": "table", "section": ["Views", "Data"], "rows": [2, 2]
            }))),
        )
        .await?;
    assert!(!sliced.is_error.unwrap_or(false), "{}", first_text(&sliced));
    assert_eq!(
        sliced.structured_content.expect("sliced")["rows"],
        json!([["b", "2"]])
    );
    // An out-of-bounds row range is loud, naming the count.
    let bad_rows = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id, "view": "table", "section": ["Views", "Data"], "rows": [9, 10]
            }))),
        )
        .await?;
    assert!(bad_rows.is_error.unwrap_or(false), "bad rows must be loud");

    // toc + links: every view-switched payload carries the
    // discriminator. (links is retired-faithful — the graph report
    // never carried a version token; toc does, like the retired
    // doc_toc.)
    for view in ["toc", "links"] {
        let out = client
            .call_tool(
                CallToolRequestParams::new("read")
                    .with_arguments(args(&json!({"target": doc_id, "view": view}))),
            )
            .await?;
        assert!(!out.is_error.unwrap_or(false), "{}", first_text(&out));
        let json = out.structured_content.expect("view payload");
        assert_eq!(json["view"], view, "{json}");
    }
    let toc_json = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": doc_id, "view": "toc"}))),
        )
        .await?
        .structured_content
        .expect("toc view");
    assert_eq!(
        toc_json["entries"].as_array().expect("entries")[0]["title"],
        "Alpha"
    );

    // Issue targets: full reads work unchanged (the numbered surface);
    // `meta` serves the issue's identity and raw frontmatter inventory;
    // `section` and `links` serve the issue through the same canonical
    // resolution the doc serves; `table` fails on content (no table),
    // never on kind; `toc` refuses with its recorded reason only.
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Viewed issue"}))),
        )
        .await?;
    let issue_id = issue.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let issue_read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({"target": issue_id}))),
        )
        .await?;
    assert!(
        !issue_read.is_error.unwrap_or(false),
        "{}",
        first_text(&issue_read)
    );
    assert_eq!(
        issue_read.structured_content.expect("issue read")["target"],
        "issue"
    );
    let issue_meta = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": issue_id, "view": "meta"}))),
        )
        .await?;
    assert!(
        !issue_meta.is_error.unwrap_or(false),
        "{}",
        first_text(&issue_meta)
    );
    let issue_meta_json = issue_meta.structured_content.expect("issue meta view");
    assert_eq!(issue_meta_json["view"], "meta");
    assert_eq!(issue_meta_json["doc_type"], "task");
    assert_eq!(issue_meta_json["title"], "Viewed issue");
    assert!(
        issue_meta_json.get("category").is_none(),
        "the issue meta payload carries no category: {issue_meta_json}"
    );
    // section: the issue's rendered text is the canonical scanning
    // surface — the managed History section is addressable.
    let issue_section = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id, "view": "section", "section": ["History"]
            }))),
        )
        .await?;
    assert!(
        !issue_section.is_error.unwrap_or(false),
        "section serves an issue target: {}",
        first_text(&issue_section)
    );
    let issue_section_json = issue_section.structured_content.expect("issue section");
    assert_eq!(issue_section_json["view"], "section");
    assert_eq!(issue_section_json["id"], issue_id);
    assert!(
        issue_section_json["version"]
            .as_str()
            .is_some_and(|version| version.starts_with("sha256:")),
        "{issue_section_json}"
    );
    // links: the issue is a graph node; its neighborhood serves.
    let issue_links = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": issue_id, "view": "links"}))),
        )
        .await?;
    assert!(
        !issue_links.is_error.unwrap_or(false),
        "links serves an issue target: {}",
        first_text(&issue_links)
    );
    let issue_links_json = issue_links.structured_content.expect("issue links");
    assert_eq!(issue_links_json["view"], "links");
    assert_eq!(issue_links_json["id"], issue_id);
    assert_eq!(issue_links_json["title"], "Viewed issue");
    assert_eq!(issue_links_json["orphans"], true, "{issue_links_json}");
    // table: the kind gate no longer fires — the content does (no table
    // in the History section), so the error names the table, not the
    // kind.
    let issue_table = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id, "view": "table", "section": ["History"]
            }))),
        )
        .await?;
    assert!(issue_table.is_error.unwrap_or(false));
    let table_message = first_text(&issue_table);
    assert!(
        !table_message.contains("doc targets only"),
        "the table view does not kind-refuse an issue: {table_message}"
    );
    assert!(
        table_message.to_lowercase().contains("table"),
        "the error names the missing table: {table_message}"
    );
    // toc: the boundary and its reason only — no alternatives menu.
    let toc_refused = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": issue_id, "view": "toc"}))),
        )
        .await?;
    assert!(toc_refused.is_error.unwrap_or(false));
    let toc_message = first_text(&toc_refused);
    assert!(
        toc_message.contains("the toc view serves doc targets only")
            && toc_message.contains("no auto-TOC subject"),
        "the toc refusal states the boundary and its reason: {toc_message}"
    );
    assert!(
        !toc_message.contains("`list`") && !toc_message.contains("issue show"),
        "the toc refusal carries no alternatives menu: {toc_message}"
    );

    // Per-view param misuse is loud (view=meta with a full-only param).
    let misuse = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": doc_id, "view": "meta", "all": true}),
        )))
        .await?;
    assert!(
        misuse.is_error.unwrap_or(false),
        "param misuse must reject: {}",
        first_text(&misuse)
    );
    assert!(
        first_text(&misuse).contains("does not apply to this view"),
        "{}",
        first_text(&misuse)
    );

    // The silent-success class: a stale full-view
    // parameter on a doc view must reject over the wire too — one probe
    // per the misuse family (range on view=toc).
    let stale_range = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": doc_id, "view": "toc", "range": [1, 2]}),
        )))
        .await?;
    assert!(
        stale_range.is_error.unwrap_or(false),
        "range on view=toc must reject loudly, never silently succeed: {}",
        first_text(&stale_range)
    );
    assert!(
        first_text(&stale_range).contains("does not apply to this view"),
        "{}",
        first_text(&stale_range)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `read` tool's `overview` view serves the
/// deterministic whole-vault summary and every `full` read carries
/// bounded telemetry (`metrics`) — both across the MCP wire.
#[tokio::test]
async fn read_overview_view_reports_whole_vault_and_full_read_omits_metrics() -> anyhow::Result<()>
{
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("read-overview-metrics"), "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Overviewed",
                "body": "# Overviewed\n\nSee [[no-such-target]]\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // The overview view is whole-vault: the `target` is ignored, any
    // reference works, and the payload carries the deterministic counts.
    let overview = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "anything-unresolvable", "view": "overview"
            }))),
        )
        .await?;
    assert!(
        !overview.is_error.unwrap_or(false),
        "{}",
        first_text(&overview)
    );
    let overview_json = overview.structured_content.expect("overview view");
    assert_eq!(overview_json["view"], "overview");
    assert_eq!(overview_json["docs"]["total"], 1, "{overview_json}");
    assert!(
        overview_json["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:")),
        "{overview_json}"
    );

    // Parameter misuse is loud over the wire.
    let misuse = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": doc_id, "view": "overview", "range": [1, 2]}),
        )))
        .await?;
    assert!(
        misuse.is_error.unwrap_or(false),
        "range on view=overview must reject loudly: {}",
        first_text(&misuse)
    );

    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({"target": doc_id}))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("full view");
    assert_eq!(read_json["view"], "full");
    assert!(read_json.get("metrics").is_none(), "{read_json}");
    assert!(read_json.get("mode").is_none(), "{read_json}");
    assert!(read_json.get("range").is_none(), "{read_json}");
    assert!(
        read_json["version"]
            .as_str()
            .is_some_and(|version| version.starts_with("sha256:")),
        "{read_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The retired read family is absent from
/// the registry and unroutable at the protocol level, while the fold
/// successor `read` IS live.
#[tokio::test]
async fn retired_read_family_deleted_and_unroutable() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("read-family-retired"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for retired in [
        "doc_read",
        "doc_toc",
        "doc_section_read",
        "doc_table_rows",
        "doc_links",
        "doc_category_get",
        "doc_frontmatter_get",
        "doc_frontmatter_list",
    ] {
        assert!(
            !names.contains(&retired),
            "{retired} must be gone from the registry: {names:?}"
        );
        let result = client.call_tool(CallToolRequestParams::new(retired)).await;
        match result {
            Err(_) => {}
            Ok(result) => {
                assert!(
                    result.is_error.unwrap_or(false),
                    "calling the retired {retired} tool must fail"
                );
            }
        }
    }
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn retired_element_list_family_deleted_and_unroutable() -> anyhow::Result<()> {
    // The 12 element list tools are gone from the registry AND
    // unroutable on the wire (call → error), while their capability
    // successors stay live: this array's first seven kind leaves fold
    // into `elements`, the comment pair routes to `comments`, and the
    // supersede pair plus `issue_deps_list` route to `read`.
    const RETIRED: &[&str] = &[
        "doc_codeblock_list",
        "doc_details_list",
        "doc_link_list",
        "doc_wikilink_list",
        "doc_related_list",
        "issue_related_list",
        "issue_subtask_list",
        "doc_comment_list",
        "issue_comment_list",
        "doc_supersedes_list",
        "issue_supersedes_list",
        "issue_deps_list",
    ];
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("list-family-retired"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for retired in RETIRED {
        assert!(
            !names.contains(retired),
            "{retired} must be gone from the registry: {names:?}"
        );
        let result = client.call_tool(CallToolRequestParams::new(*retired)).await;
        match result {
            Err(_) => {}
            Ok(result) => {
                assert!(
                    result.is_error.unwrap_or(false),
                    "calling the retired {retired} tool must fail"
                );
            }
        }
    }
    for successor in ["elements", "comments", "read"] {
        assert!(
            names.contains(&successor),
            "{successor} is a fold successor: {names:?}"
        );
    }
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn retired_listing_trio_deleted_and_unroutable() -> anyhow::Result<()> {
    // `doc_list` / `issue_list` fold into `list`
    // and `issue_subtask_set` absorbs into `issue_update` — gone from
    // the registry AND unroutable on the wire (call → error), while
    // the fold successors ARE live.
    const RETIRED: &[&str] = &["doc_list", "issue_list", "issue_subtask_set"];
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("listing-trio-retired"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for retired in RETIRED {
        assert!(
            !names.contains(retired),
            "{retired} must be gone from the registry: {names:?}"
        );
        let result = client.call_tool(CallToolRequestParams::new(*retired)).await;
        match result {
            Err(_) => {}
            Ok(result) => {
                assert!(
                    result.is_error.unwrap_or(false),
                    "calling the retired {retired} tool must fail"
                );
            }
        }
    }
    assert!(
        names.contains(&"list") && names.contains(&"issue_update"),
        "the fold successors are live: {names:?}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn list_kind_doc_paginates_and_validates_type_loudly() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("list-doc-paging"), "TEST")?).await;
    for name in ["Alpha Doc", "Bravo Doc", "Charlie Doc"] {
        let created = client
            .call_tool(
                CallToolRequestParams::new("doc_create")
                    .with_arguments(args(&json!({"doc_type": "doc", "title": name}))),
            )
            .await?;
        assert!(
            !created.is_error.unwrap_or(false),
            "{}",
            first_text(&created)
        );
    }

    // Unknown doc_type: a LOUD error naming the valid types — the
    // silent-empty listing behavior is unified to loud.
    let unknown = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "doc_type": "no-such-type"}))),
        )
        .await?;
    assert!(
        unknown.is_error.unwrap_or(false),
        "unknown doc_type must error loudly: {}",
        first_text(&unknown)
    );
    let message = first_text(&unknown);
    assert!(
        message.contains("no-such-type") && message.contains("doc"),
        "the error names the offending type and a valid value: {message}"
    );

    // limit + offset paginate the doc listing.
    let page = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 2, "offset": 1}))),
        )
        .await?;
    assert!(!page.is_error.unwrap_or(false), "{}", first_text(&page));
    let page_json = page.structured_content.expect("structured content");
    assert_eq!(
        page_json["kind"], "doc",
        "the result is kind-tagged: {page_json}"
    );
    let docs = page_json["docs"].as_array().expect("docs array");
    assert_eq!(docs.len(), 2, "offset 1 + limit 2 of 3: {page_json}");

    // limit 0 is loud.
    let zero = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 0}))),
        )
        .await?;
    assert!(
        zero.is_error.unwrap_or(false),
        "limit 0 must error loudly: {}",
        first_text(&zero)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The unified `list` tool's declared default holds ON THE
/// WIRE. The served description, field schema, vault guide, and README
/// all promise `limit` defaults to 20 (the `search` precedent) — a
/// `kind: doc` call with NO `limit` over a >20-doc vault must return
/// exactly 20 rows, not the unbounded pool (the bounding purpose of
/// the pagination seam).
#[tokio::test]
async fn list_default_limit_caps_the_doc_listing_at_twenty() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("list-default-limit"), "TEST")?).await;
    for i in 0..25 {
        let created = client
            .call_tool(
                CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                    "doc_type": "doc",
                    "title": format!("Bulk Doc {i:02}"),
                }))),
            )
            .await?;
        assert!(
            !created.is_error.unwrap_or(false),
            "doc_create {i:02}: {}",
            first_text(&created)
        );
    }

    // NO `limit` param: the declared default (20) applies — not the
    // unbounded pool.
    let listed = client
        .call_tool(CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "doc"}))))
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let list_json = listed.structured_content.expect("structured content");
    let docs = list_json["docs"].as_array().expect("docs array");
    assert_eq!(
        docs.len(),
        20,
        "a no-limit listing must default to 20 rows (the served promise), got {}",
        docs.len()
    );

    // Omitting `limit` is behaviorally identical to sending the
    // explicit default 20.
    let explicit = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 20}))),
        )
        .await?;
    assert!(
        !explicit.is_error.unwrap_or(false),
        "{}",
        first_text(&explicit)
    );
    let explicit_json = explicit.structured_content.expect("structured content");
    let explicit_ids: Vec<String> = explicit_json["docs"]
        .as_array()
        .expect("docs array")
        .iter()
        .map(|doc| doc["id"].as_str().expect("doc id").to_string())
        .collect();
    let default_ids: Vec<String> = docs
        .iter()
        .map(|doc| doc["id"].as_str().expect("doc id").to_string())
        .collect();
    assert_eq!(
        default_ids, explicit_ids,
        "omitted limit must equal the explicit default 20"
    );

    // `offset` rides past the default window: offset 20 with no limit
    // serves the remaining tail rows.
    let tail = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "offset": 20}))),
        )
        .await?;
    assert!(!tail.is_error.unwrap_or(false), "{}", first_text(&tail));
    let tail_json = tail.structured_content.expect("structured content");
    let tail_docs = tail_json["docs"].as_array().expect("docs array");
    assert_eq!(
        tail_docs.len(),
        5,
        "offset 20 past the default window serves the 5-row tail: {tail_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `search` result carries truncation truth: the applied `limit`, the
/// pre-limit `total` match count, and `truncated` (true iff more matches
/// exist than the returned hits) — pinned on a partial page, a full page,
/// and a limit larger than the corpus. The hit carries its identity
/// fields only: no score, null status omitted, `archived` omitted when
/// false.
#[tokio::test]
async fn search_reports_truncation_truth_and_lean_hits() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("search-truncation"), "TEST")?).await;
    for i in 0..3 {
        create_doc(
            &client,
            "doc",
            &format!("Zebra {i}"),
            "zebra migration body",
        )
        .await?;
    }

    // Partial page: 2 of 3 matches.
    let partial = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "zebra", "limit": 2, "scope": "docs"}),
        )))
        .await?;
    assert!(
        !partial.is_error.unwrap_or(false),
        "{}",
        first_text(&partial)
    );
    let partial_json = partial.structured_content.expect("structured content");
    let hits = partial_json["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 2, "{partial_json}");
    assert_eq!(partial_json["limit"], 2, "{partial_json}");
    assert_eq!(partial_json["truncated"], true, "{partial_json}");
    assert_eq!(partial_json["total"], 3, "{partial_json}");
    for hit in hits {
        for field in ["path", "title", "doc_type"] {
            assert!(hit.get(field).is_some(), "missing {field}: {hit}");
        }
        assert!(hit.get("score").is_none(), "score must be dropped: {hit}");
        assert!(hit.get("status").is_none(), "null status omitted: {hit}");
        assert!(
            hit.get("archived").is_none(),
            "archived false omitted: {hit}"
        );
    }

    // Full page: limit == total returns every match, not truncated.
    let full = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "zebra", "limit": 3, "scope": "docs"}),
        )))
        .await?;
    assert!(!full.is_error.unwrap_or(false), "{}", first_text(&full));
    let full_json = full.structured_content.expect("structured content");
    assert_eq!(full_json["limit"], 3, "{full_json}");
    assert_eq!(full_json["truncated"], false, "{full_json}");
    assert_eq!(full_json["total"], 3, "{full_json}");
    assert_eq!(full_json["hits"].as_array().map(Vec::len), Some(3));

    // Limit larger than the corpus.
    let wide = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "zebra", "limit": 50, "scope": "docs"}),
        )))
        .await?;
    assert!(!wide.is_error.unwrap_or(false), "{}", first_text(&wide));
    let wide_json = wide.structured_content.expect("structured content");
    assert_eq!(wide_json["limit"], 50, "{wide_json}");
    assert_eq!(wide_json["truncated"], false, "{wide_json}");
    assert_eq!(wide_json["total"], 3, "{wide_json}");
    assert_eq!(wide_json["hits"].as_array().map(Vec::len), Some(3));

    // limit 0 rejects loudly.
    let zero = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "zebra", "limit": 0}))),
        )
        .await?;
    assert!(
        zero.is_error.unwrap_or(false),
        "limit 0 must error loudly: {}",
        first_text(&zero)
    );
    assert!(
        first_text(&zero).contains("limit"),
        "the rejection names the limit: {}",
        first_text(&zero)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A search hit keeps `status` when present and carries `archived: true`
/// for a compacted closed-issue record; the false flag stays omitted.
#[tokio::test]
async fn search_hit_keeps_status_and_archived_flag_when_set() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("search-hit-signals"), "TEST")?).await;
    create_issue(&client, "Zebra open task", "zebra signal").await?;
    let archived_id = create_issue(&client, "Zebra archived task", "zebra signal").await?;

    let step = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": archived_id,
                "status": "in_progress",
                "expect_version": mcp_issue_version(&client, &archived_id).await,
            }))),
        )
        .await?;
    assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": archived_id,
                "close": "done",
                "expect_version": mcp_issue_version(&client, &archived_id).await,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));

    let found = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "zebra", "limit": 10, "scope": "issues"}),
        )))
        .await?;
    assert!(!found.is_error.unwrap_or(false), "{}", first_text(&found));
    let found_json = found.structured_content.expect("structured content");
    let hits = found_json["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 2, "{found_json}");

    let open_hit = hits
        .iter()
        .find(|hit| hit["title"] == "Zebra open task")
        .expect("open hit");
    assert_eq!(open_hit["status"], "open", "{open_hit}");
    assert!(
        open_hit.get("archived").is_none(),
        "archived false omitted: {open_hit}"
    );
    assert!(open_hit.get("score").is_none(), "score dropped: {open_hit}");

    let archived_hit = hits
        .iter()
        .find(|hit| hit["title"] == "Zebra archived task")
        .expect("archived hit");
    assert_eq!(archived_hit["archived"], true, "{archived_hit}");
    assert_eq!(archived_hit["status"], "closed", "{archived_hit}");
    assert!(
        archived_hit["path"]
            .as_str()
            .is_some_and(|path| path.starts_with("issues/.archive/closed.jsonl#")),
        "the archived record path: {archived_hit}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The unified `list` result carries the applied window and the
/// pre-window total for every kind: a partial page derives its
/// continuation from `offset + rows.len() < total`, a full page carries
/// the window and total with no continuation, and an offset past the end
/// is an empty page with `total` intact.
#[tokio::test]
async fn list_reports_page_info_on_partial_full_and_past_end_pages() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("list-page-info"), "TEST")?).await;
    for i in 0..7 {
        create_doc(&client, "doc", &format!("Paged {i}"), "body").await?;
    }

    // Partial page: 5 of 7 rows; the continuation starts at offset 5.
    let first = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 5}))),
        )
        .await?;
    assert!(!first.is_error.unwrap_or(false), "{}", first_text(&first));
    let first_json = first.structured_content.expect("structured content");
    assert_eq!(first_json["kind"], "doc", "{first_json}");
    assert_eq!(first_json["limit"], 5, "{first_json}");
    assert_eq!(first_json["offset"], 0, "{first_json}");
    assert_eq!(first_json["total"], 7, "{first_json}");
    let first_rows = first_json["docs"].as_array().expect("docs array");
    assert_eq!(first_rows.len(), 5, "{first_json}");
    let next_offset = first_json["offset"].as_u64().expect("offset")
        + u64::try_from(first_rows.len()).expect("row count");
    assert_eq!(next_offset, 5, "the continuation starts at offset 5");
    assert!(
        next_offset < first_json["total"].as_u64().expect("total"),
        "a partial page carries a continuation: {first_json}"
    );

    // Tail page: offset 5 serves the last 2 rows, no continuation.
    let tail = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 5, "offset": 5}))),
        )
        .await?;
    assert!(!tail.is_error.unwrap_or(false), "{}", first_text(&tail));
    let tail_json = tail.structured_content.expect("structured content");
    assert_eq!(tail_json["limit"], 5, "{tail_json}");
    assert_eq!(tail_json["offset"], 5, "{tail_json}");
    assert_eq!(tail_json["total"], 7, "{tail_json}");
    let tail_rows = tail_json["docs"].as_array().expect("docs array");
    assert_eq!(tail_rows.len(), 2, "{tail_json}");
    assert_eq!(
        tail_json["offset"].as_u64().expect("offset")
            + u64::try_from(tail_rows.len()).expect("row count"),
        7,
        "the tail page reaches the total: no continuation"
    );

    // Full page: limit >= total carries the window and total.
    let full = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 10}))),
        )
        .await?;
    assert!(!full.is_error.unwrap_or(false), "{}", first_text(&full));
    let full_json = full.structured_content.expect("structured content");
    assert_eq!(full_json["limit"], 10, "{full_json}");
    assert_eq!(full_json["offset"], 0, "{full_json}");
    assert_eq!(full_json["total"], 7, "{full_json}");
    assert_eq!(full_json["docs"].as_array().map(Vec::len), Some(7));

    // Offset past the end: an empty page with total intact.
    let past = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 5, "offset": 99}))),
        )
        .await?;
    assert!(!past.is_error.unwrap_or(false), "{}", first_text(&past));
    let past_json = past.structured_content.expect("structured content");
    assert_eq!(past_json["limit"], 5, "{past_json}");
    assert_eq!(past_json["offset"], 99, "{past_json}");
    assert_eq!(past_json["total"], 7, "{past_json}");
    assert_eq!(past_json["docs"].as_array().map(Vec::len), Some(0));

    // limit 0 still rejects loudly.
    let zero = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "doc", "limit": 0}))),
        )
        .await?;
    assert!(
        zero.is_error.unwrap_or(false),
        "limit 0 must error loudly: {}",
        first_text(&zero)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The issue arm carries the window and total on a tail page:
/// `list {kind: "issue", limit: 5, offset: 55}` on a 57-issue vault
/// returns the last two rows with `offset: 55` and `total: 57`; the ready
/// arm carries the same page facts.
#[tokio::test]
async fn list_issue_tail_page_on_57_issue_vault() -> anyhow::Result<()> {
    let root = temp_vault("list-issue-tail");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let dir = root.join("issues/open");
    fs::create_dir_all(&dir)?;
    for i in 0..57 {
        let id = format!("TEST-a{i:05}");
        fs::write(
            dir.join(format!("{id}.md")),
            format!(
                "---\nid: \"{id}\"\ntitle: \"Issue {i:02}\"\ntype: \"task\"\nstatus: \"open\"\n\
                 priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
                 updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n"
            ),
        )?;
    }

    let page = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "limit": 5, "offset": 55}))),
        )
        .await?;
    assert!(!page.is_error.unwrap_or(false), "{}", first_text(&page));
    let page_json = page.structured_content.expect("structured content");
    assert_eq!(page_json["kind"], "issue", "{page_json}");
    assert_eq!(page_json["limit"], 5, "{page_json}");
    assert_eq!(page_json["offset"], 55, "{page_json}");
    assert_eq!(page_json["total"], 57, "{page_json}");
    assert_eq!(
        page_json["issues"].as_array().map(Vec::len),
        Some(2),
        "{page_json}"
    );

    let ready = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "ready", "limit": 5, "offset": 55}))),
        )
        .await?;
    assert!(!ready.is_error.unwrap_or(false), "{}", first_text(&ready));
    let ready_json = ready.structured_content.expect("structured content");
    assert_eq!(ready_json["kind"], "ready", "{ready_json}");
    assert_eq!(ready_json["limit"], 5, "{ready_json}");
    assert_eq!(ready_json["offset"], 55, "{ready_json}");
    assert_eq!(ready_json["total"], 57, "{ready_json}");
    assert_eq!(
        ready_json["issues"].as_array().map(Vec::len),
        Some(2),
        "{ready_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn list_kind_issue_loud_validations_and_kind_mismatches() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("list-issue-loud"), "TEST")?).await;
    create_issue(&client, "A Task", "body").await?;

    // Unknown issue_type: LOUD, naming the valid types.
    let unknown_type = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "issue_type": "taask"}))),
        )
        .await?;
    assert!(
        unknown_type.is_error.unwrap_or(false),
        "unknown issue_type must error loudly: {}",
        first_text(&unknown_type)
    );
    let message = first_text(&unknown_type);
    assert!(
        message.contains("taask") && message.contains("task") && message.contains("bug"),
        "the error names the offending type and the valid set: {message}"
    );

    // Kind-mismatched parameters are rejected loudly — never silently
    // ignored (the read-view param-misuse doctrine).
    for mismatched in [
        json!({"kind": "issue", "doc_type": "doc"}),
        json!({"kind": "doc", "status": "open"}),
        json!({"kind": "doc", "issue_type": "task"}),
        json!({"kind": "doc", "sort": "id"}),
        json!({"kind": "doc", "label": "x"}),
        json!({"kind": "doc", "reverse": true}),
    ] {
        let mismatch = client
            .call_tool(CallToolRequestParams::new("list").with_arguments(args(&mismatched)))
            .await;
        match mismatch {
            Err(err) => assert!(
                !err.to_string().is_empty(),
                "kind-mismatched params must be loud: {mismatched}"
            ),
            Ok(result) => assert!(
                result.is_error.unwrap_or(false),
                "kind-mismatched params must error loudly: {mismatched}"
            ),
        }
    }

    // label + reverse surface on the issue arm (the CLI-only flags of
    // the retired tool join the unified surface). Fixture: one labeled
    // issue via issue_update's label op.
    let created = create_issue(&client, "Unlabeled", "body").await?;
    let version = mcp_issue_version(&client, &created).await;
    let labeled = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": created,
                "expect_version": version,
                "label": ["infra"]
            }))),
        )
        .await?;
    assert!(
        !labeled.is_error.unwrap_or(false),
        "{}",
        first_text(&labeled)
    );

    // The label filter matches any of the wanted labels.
    let by_label = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "label": "infra"}))),
        )
        .await?;
    assert!(
        !by_label.is_error.unwrap_or(false),
        "{}",
        first_text(&by_label)
    );
    let by_label_json = by_label.structured_content.expect("structured content");
    let matched = by_label_json["issues"].as_array().expect("issues array");
    assert_eq!(
        matched.len(),
        1,
        "the labeled issue matches: {by_label_json}"
    );
    assert_eq!(matched[0]["labels"][0], "infra");

    // reverse flips the sort order.
    let forward = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "sort": "id"}))),
        )
        .await?
        .structured_content
        .expect("structured content");
    let reversed = client
        .call_tool(CallToolRequestParams::new("list").with_arguments(args(
            &json!({"kind": "issue", "sort": "id", "reverse": true}),
        )))
        .await?
        .structured_content
        .expect("structured content");
    let forward_ids: Vec<&str> = forward["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("id"))
        .collect();
    let mut reversed_ids: Vec<String> = forward_ids.iter().map(|id| (*id).to_string()).collect();
    reversed_ids.reverse();
    let reversed_ids: Vec<&str> = reversed_ids.iter().map(String::as_str).collect();
    let got: Vec<&str> = reversed["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("id"))
        .collect();
    assert_eq!(got, reversed_ids, "reverse flips the order: {reversed}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn search_issue_scope_filters_by_issue_type() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-query-type"), "TEST")?).await;
    // The default issue type is `task`; create the bug issue explicitly.
    let bug = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Bug One",
                "body": "elderberry juice",
                "issue_type": "bug",
            }))),
        )
        .await?;
    assert!(!bug.is_error.unwrap_or(false), "{}", first_text(&bug));
    create_issue(&client, "Task One", "elderberry juice").await?;

    // The retired `issue_query`'s `type:` filter rides
    // the DSL string under scope=issues, unchanged.
    let bugs = client
        .call_tool(
            CallToolRequestParams::new("search").with_arguments(args(&json!({
                "query": "type:bug elderberry",
                "limit": 10,
                "scope": "issues",
            }))),
        )
        .await?;
    assert!(!bugs.is_error.unwrap_or(false), "{}", first_text(&bugs));
    let bugs_json = bugs.structured_content.expect("structured content");
    let hits = bugs_json["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 1, "{bugs_json}");
    assert_eq!(hits[0]["title"], "Bug One");

    teardown(server_handle, client).await;
    Ok(())
}

/// The `list` tool's issue arm honors the `status`/`sort`/`limit`
/// params mirroring the CLI `issue list` flags — same semantics, same
/// defaults (sort defaults to severity, highest impact first, with the
/// priority tiebreak; severity is undeclared in this fixture, so the
/// tiebreak decides. Limit defaults to 20, the `search` precedent).
/// Behavioral parity for the
/// filtered listing both transports share.
#[tokio::test]
async fn list_kind_issue_honors_status_type_sort_limit() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-list-params"), "TEST")?).await;
    let alpha = create_issue(&client, "Alpha Task", "alpha body").await?;
    let bravo = create_issue(&client, "Bravo Task", "bravo body").await?;
    let charlie = create_issue(&client, "Charlie Task", "charlie body").await?;

    // Shape the fixture: alpha unassigned (default), bravo priority
    // High, charlie moved to in_progress.
    let bravo_version = mcp_issue_version(&client, &bravo).await;
    let bump = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": bravo,
                "expect_version": bravo_version,
                "priority": "High",
            }))),
        )
        .await?;
    assert!(!bump.is_error.unwrap_or(false), "{}", first_text(&bump));
    let charlie_version = mcp_issue_version(&client, &charlie).await;
    let move_status = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": charlie,
                "expect_version": charlie_version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(
        !move_status.is_error.unwrap_or(false),
        "{}",
        first_text(&move_status)
    );

    // Default sort = severity desc, tiebreak priority desc (CLI
    // default; severity is undeclared in this fixture, so the priority
    // tiebreak decides): bravo(High), then the unassigned pair in
    // ascending-id tie-break order.
    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    let list_json = listed.structured_content.expect("structured content");
    let ids: Vec<&str> = list_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    let mut tied = [alpha.clone(), charlie.clone()];
    tied.sort();
    let tied: Vec<&str> = tied.iter().map(String::as_str).collect();
    assert_eq!(ids, [vec![bravo.as_str()], tied].concat());

    // status filter: only the in_progress issue survives.
    let filtered = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "status": "in_progress"}))),
        )
        .await?;
    let filtered_json = filtered.structured_content.expect("structured content");
    let filtered_ids: Vec<&str> = filtered_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    assert_eq!(filtered_ids, vec![charlie.as_str()]);

    // sort=id overrides the default.
    let by_id = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "sort": "id"}))),
        )
        .await?;
    let by_id_json = by_id.structured_content.expect("structured content");
    let id_order: Vec<&str> = by_id_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    let mut sorted_ids = id_order.clone();
    sorted_ids.sort_unstable();
    assert_eq!(id_order, sorted_ids, "sort=id orders by id");

    // limit caps the result AFTER sorting (the top-priority row wins).
    let capped = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "issue", "limit": 1}))),
        )
        .await?;
    let capped_json = capped.structured_content.expect("structured content");
    let capped_ids: Vec<&str> = capped_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    assert_eq!(capped_ids, vec![bravo.as_str()]);

    // Error shapes mirror the CLI: limit 0 and unknown columns/statuses
    // are loud errors.
    for bad in [
        json!({"kind": "issue", "limit": 0}),
        json!({"kind": "issue", "sort": "bogus"}),
        json!({"kind": "issue", "status": "bogus"}),
    ] {
        let error = client
            .call_tool(CallToolRequestParams::new("list").with_arguments(args(&bad)))
            .await;
        match error {
            Err(err) => assert!(
                err.to_string().contains("invalid") || !err.to_string().is_empty(),
                "limit 0 / bad sort / bad status must be loud: {err}"
            ),
            Ok(result) => assert!(
                result.is_error.unwrap_or(false),
                "bad list(kind: issue) params must error loudly: {bad}"
            ),
        }
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// The `list` tool's ready kind lists the derived ready queue: issues
/// with an open blocker are excluded, closing the blocker readies them,
/// the issue-side filters compose, and the doc-side params are rejected
/// loudly.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn list_kind_ready_lists_the_derived_ready_queue() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("issue-list-ready"), "TEST")?).await;
    let free = create_issue(&client, "Free work", "free body").await?;
    let blocked = create_issue(&client, "Blocked work", "blocked body").await?;
    let blocker = create_issue(&client, "Blocker", "blocker body").await?;

    // `blocked` gains the dependency edge through the shared element op.
    let blocked_version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": blocked_version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));

    // kind: issue is the unfiltered listing.
    let unfiltered = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "issue"}))),
        )
        .await?;
    let unfiltered_json = unfiltered.structured_content.expect("structured content");
    assert_eq!(
        unfiltered_json["issues"].as_array().expect("issues").len(),
        3,
        "{unfiltered_json}"
    );

    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "ready"}))),
        )
        .await?;
    let list_json = listed.structured_content.expect("structured content");
    assert_eq!(list_json["kind"], "ready", "{list_json}");
    let mut ids: Vec<&str> = list_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    ids.sort_unstable();
    let mut expected = vec![free.as_str(), blocker.as_str()];
    expected.sort_unstable();
    assert_eq!(
        ids, expected,
        "the open blocker excludes its issue: {list_json}"
    );

    // The window applies to the ready listing like the issue listing.
    let capped = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "ready", "limit": 1}))),
        )
        .await?;
    let capped_json = capped.structured_content.expect("structured content");
    assert_eq!(
        capped_json["issues"].as_array().expect("issues").len(),
        1,
        "{capped_json}"
    );

    // Closing the blocker readies the blocked issue (the FSM requires
    // the in_progress step before a close).
    let blocker_version = mcp_issue_version(&client, &blocker).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocker,
                "expect_version": blocker_version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));
    let blocker_version = mcp_issue_version(&client, &blocker).await;
    let close = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocker,
                "expect_version": blocker_version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(!close.is_error.unwrap_or(false), "{}", first_text(&close));

    let listed = client
        .call_tool(
            CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": "ready"}))),
        )
        .await?;
    let list_json = listed.structured_content.expect("structured content");
    let mut ids: Vec<&str> = list_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    ids.sort_unstable();
    let mut expected = vec![free.as_str(), blocked.as_str()];
    expected.sort_unstable();
    assert_eq!(
        ids, expected,
        "the closed blocker readies the issue: {list_json}"
    );

    // The doc-side param is rejected loudly on kind: ready.
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("list")
                .with_arguments(args(&json!({"kind": "ready", "doc_type": "doc"}))),
        )
        .await;
    match rejected {
        Err(err) => assert!(!err.to_string().is_empty(), "must be loud: {err}"),
        Ok(result) => assert!(
            result.is_error.unwrap_or(false),
            "doc_type must be rejected on kind: ready"
        ),
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// Write `deps.close_gating` through the MCP `config_set` tool (the
/// registry-driven, token-CAS write path).
async fn mcp_set_close_gating(client: &Client, mode: &str) -> anyhow::Result<()> {
    let got = client
        .call_tool(
            CallToolRequestParams::new("config").with_arguments(args(&json!({
                "action": "get",
                "key": "deps.close_gating",
            }))),
        )
        .await?;
    assert!(!got.is_error.unwrap_or(false), "{}", first_text(&got));
    let token = got.structured_content.as_ref().expect("structured content")["version"]
        .as_str()
        .expect("config version token")
        .to_string();
    let set = client
        .call_tool(
            CallToolRequestParams::new("config_set").with_arguments(args(&json!({
                "key": "deps.close_gating",
                "value": mode,
                "expect_version": token,
            }))),
        )
        .await?;
    assert!(
        !set.is_error.unwrap_or(false),
        "config_set deps.close_gating {mode}: {}",
        first_text(&set)
    );
    let after = client
        .call_tool(
            CallToolRequestParams::new("config").with_arguments(args(&json!({
                "action": "get",
                "key": "deps.close_gating",
            }))),
        )
        .await?;
    assert_eq!(
        after
            .structured_content
            .as_ref()
            .expect("structured content")["value"],
        mode,
        "config_set must write the value"
    );
    Ok(())
}

/// The opt-in dependency close guard over MCP: `block` refuses an
/// explicit close while an open blocker exists — the ONE envelope,
/// before any write — `force` overrides, and `report` closes with the
/// bounded warning naming the open blocker on the summary.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_block_report_and_force() -> anyhow::Result<()> {
    let root = temp_vault("close-gating");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));

    // The simple workflow needs the in_progress step before a close.
    let version = mcp_issue_version(&client, &blocked).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));

    mcp_set_close_gating(&client, "block").await?;
    let version = mcp_issue_version(&client, &blocked).await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "block refuses over MCP: {}",
        first_text(&refused)
    );
    let text = first_text(&refused);
    assert!(
        text.contains("cannot close") && text.contains(&blocker),
        "the refusal names the open blocker: {text}"
    );
    assert!(
        text.contains("(open)"),
        "the refusal annotates the blocker status: {text}"
    );
    let vault = Vault::discover(&root)?;
    let on_disk = nask_core::issue::read_issue(&vault, &blocked)?;
    assert_eq!(
        on_disk.status,
        nask_core::issue::IssueStatus::InProgress,
        "the refusal wrote nothing"
    );
    assert!(
        !on_disk
            .history
            .iter()
            .any(|entry| entry.contains("closed:")),
        "no close landed: {:?}",
        on_disk.history
    );

    let version = mcp_issue_version(&client, &blocked).await;
    let forced = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
                "force": true,
            }))),
        )
        .await?;
    assert!(
        !forced.is_error.unwrap_or(false),
        "force overrides: {}",
        first_text(&forced)
    );
    let vault = Vault::discover(&root)?;
    assert_eq!(
        nask_core::issue::read_issue(&vault, &blocked)?.status,
        nask_core::issue::IssueStatus::Closed
    );

    // report: the close proceeds and the summary carries the warning.
    let blocked_second = create_issue(&client, "Second blocked", "body").await?;
    let blocker_second = create_issue(&client, "Second blocker", "body").await?;
    let version = mcp_issue_version(&client, &blocked_second).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked_second,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker_second}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked_second).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked_second,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));

    mcp_set_close_gating(&client, "report").await?;
    let version = mcp_issue_version(&client, &blocked_second).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked_second,
                "expect_version": version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(
        !closed.is_error.unwrap_or(false),
        "report closes: {}",
        first_text(&closed)
    );
    let payload = closed.structured_content.expect("structured content");
    let warnings = payload["warnings"].as_array().expect("warnings array");
    assert!(
        warnings.iter().any(|warning| {
            warning["rule"] == "BLOCKED-OPEN"
                && warning["message"].as_str().is_some_and(|message| {
                    message.contains(&blocker_second) && message.contains("(open)")
                })
        }),
        "the report warning names and annotates the open blocker: {payload}"
    );
    assert!(
        warnings.iter().any(|warning| {
            warning["path"].as_str().is_some_and(|path| {
                path.contains(".archive/closed.jsonl#") && path.contains(&blocked_second)
            })
        }),
        "the report warning points at the post-close location: {payload}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The guard also applies under the full FSM workflow: the refusal runs
/// before the machine's close wall and `force` closes from `integrate`.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_applies_on_the_fsm_workflow() -> anyhow::Result<()> {
    let root = temp_vault("close-gating-fsm");
    enable_fsm(&root);
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let version = mcp_issue_version(&client, &blocked).await;
        let step = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                    "id": blocked,
                    "expect_version": version,
                    "status": status,
                }))),
            )
            .await?;
        assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    }

    mcp_set_close_gating(&client, "block").await?;
    let version = mcp_issue_version(&client, &blocked).await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "the FSM vault refuses too: {}",
        first_text(&refused)
    );
    assert!(
        first_text(&refused).contains(&blocker),
        "{}",
        first_text(&refused)
    );

    let version = mcp_issue_version(&client, &blocked).await;
    let forced = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
                "force": true,
            }))),
        )
        .await?;
    assert!(
        !forced.is_error.unwrap_or(false),
        "force closes from integrate: {}",
        first_text(&forced)
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A status write that lands on `closed` is a close entry point over
/// MCP: the guard refuses under `block` (the ONE envelope, before any
/// write), `force` overrides, and `report` closes with the warning on
/// the summary.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_guards_status_closed() -> anyhow::Result<()> {
    let root = temp_vault("close-gating-status");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));
    mcp_set_close_gating(&client, "block").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "closed",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "a status write to closed is a guarded close: {}",
        first_text(&refused)
    );
    assert!(
        first_text(&refused).contains(&blocker),
        "{}",
        first_text(&refused)
    );
    let vault = Vault::discover(&root)?;
    let on_disk = nask_core::issue::read_issue(&vault, &blocked)?;
    assert_eq!(
        on_disk.status,
        nask_core::issue::IssueStatus::InProgress,
        "the refusal wrote nothing"
    );

    let version = mcp_issue_version(&client, &blocked).await;
    let forced = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "closed",
                "force": true,
            }))),
        )
        .await?;
    assert!(
        !forced.is_error.unwrap_or(false),
        "force closes through the status write: {}",
        first_text(&forced)
    );
    let vault = Vault::discover(&root)?;
    assert_eq!(
        nask_core::issue::read_issue(&vault, &blocked)?.status,
        nask_core::issue::IssueStatus::Closed
    );

    // report: the status write closes with the warning on the summary.
    let blocked_second = create_issue(&client, "Second blocked", "body").await?;
    let blocker_second = create_issue(&client, "Second blocker", "body").await?;
    let version = mcp_issue_version(&client, &blocked_second).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked_second,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker_second}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked_second).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked_second,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));
    mcp_set_close_gating(&client, "report").await?;

    let version = mcp_issue_version(&client, &blocked_second).await;
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked_second,
                "expect_version": version,
                "status": "closed",
            }))),
        )
        .await?;
    assert!(
        !closed.is_error.unwrap_or(false),
        "report proceeds: {}",
        first_text(&closed)
    );
    let payload = closed.structured_content.expect("structured content");
    let warnings = payload["warnings"].as_array().expect("warnings array");
    assert!(
        warnings.iter().any(|warning| {
            warning["rule"] == "BLOCKED-OPEN"
                && warning["message"].as_str().is_some_and(|message| {
                    message.contains(&blocker_second) && message.contains("(open)")
                })
        }),
        "the report warning names and annotates the open blocker: {payload}"
    );
    assert!(
        warnings.iter().any(|warning| {
            warning["path"].as_str().is_some_and(|path| {
                path.contains(".archive/closed.jsonl#") && path.contains(&blocked_second)
            })
        }),
        "the report warning points at the post-close location: {payload}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A wrong-shaped `deps:` block (the bad-indent slip parses the block to
/// null) is loud on the config surface and never falls open over MCP:
/// `config check` reports it and a close is refused instead of proceeding
/// silently unguarded.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_bad_shape_config_is_loud() -> anyhow::Result<()> {
    use std::fmt::Write as _;
    let root = temp_vault("close-gating-shape");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));

    // The bad-indent slip: `deps` parses to null, `close_gating` lands at
    // the top level — and the guard must not read the silent default.
    let nask_yaml = root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&nask_yaml)?;
    let _ = writeln!(text, "deps:\nclose_gating: block");
    fs::write(&nask_yaml, text)?;

    let check = client
        .call_tool(
            CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "check"}))),
        )
        .await?;
    let checked = first_text(&check);
    assert!(
        checked.contains("deps") && checked.contains("must be a mapping"),
        "config check is loud: {checked}"
    );

    let version = mcp_issue_version(&client, &blocked).await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "a wrong-shaped deps block never falls open: {}",
        first_text(&refused)
    );
    let text = first_text(&refused);
    assert!(text.contains("deps: must be a mapping"), "{text}");
    let vault = Vault::discover(&root)?;
    assert_eq!(
        nask_core::issue::read_issue(&vault, &blocked)?.status,
        nask_core::issue::IssueStatus::InProgress,
        "the refusal wrote nothing"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A misnamed key inside a well-shaped `deps` block (`close_gatting`) is
/// loud over MCP and never falls open: `config check` reports it and the
/// close is refused.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_misnamed_key_is_loud() -> anyhow::Result<()> {
    use std::fmt::Write as _;
    let root = temp_vault("close-gating-keys");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));

    let nask_yaml = root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&nask_yaml)?;
    let _ = writeln!(text, "deps:\n  close_gatting: block");
    fs::write(&nask_yaml, text)?;

    let check = client
        .call_tool(
            CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "check"}))),
        )
        .await?;
    let checked = first_text(&check);
    assert!(
        checked.contains("close_gatting"),
        "config check is loud: {checked}"
    );

    let version = mcp_issue_version(&client, &blocked).await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "a misnamed opt-in never falls open: {}",
        first_text(&refused)
    );
    let text = first_text(&refused);
    assert!(text.contains("close_gatting"), "{text}");
    let vault = Vault::discover(&root)?;
    assert_eq!(
        nask_core::issue::read_issue(&vault, &blocked)?.status,
        nask_core::issue::IssueStatus::InProgress,
        "the refusal wrote nothing"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A misspelled `deps` block name carrying the guard child
/// (`dependencies:`) is loud over MCP and never falls open: `config check`
/// reports the stray guard key and the close is refused.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_misspelled_block_name_is_loud() -> anyhow::Result<()> {
    use std::fmt::Write as _;
    let root = temp_vault("close-gating-block-name");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));

    let nask_yaml = root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&nask_yaml)?;
    let _ = writeln!(text, "dependencies:\n  close_gating: block");
    fs::write(&nask_yaml, text)?;

    let check = client
        .call_tool(
            CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "check"}))),
        )
        .await?;
    let checked = first_text(&check);
    assert!(
        checked.contains("close_gating"),
        "config check is loud: {checked}"
    );

    let version = mcp_issue_version(&client, &blocked).await;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "close": "done",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "a misspelled block name never falls open: {}",
        first_text(&refused)
    );
    let text = first_text(&refused);
    assert!(text.contains("close_gating"), "{text}");
    let vault = Vault::discover(&root)?;
    assert_eq!(
        nask_core::issue::read_issue(&vault, &blocked)?.status,
        nask_core::issue::IssueStatus::InProgress,
        "the refusal wrote nothing"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A guard-shaped top-level key — the case/separator variants and a
/// sequence-borne guard child — is loud over MCP and never falls open:
/// `config check` reports it and the close is refused.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[tokio::test]
async fn issue_update_close_gating_top_level_near_miss_is_loud() -> anyhow::Result<()> {
    let root = temp_vault("close-gating-top-level");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let blocked = create_issue(&client, "Blocked work", "body").await?;
    let blocker = create_issue(&client, "Blocker", "body").await?;

    let version = mcp_issue_version(&client, &blocked).await;
    let add = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": blocked,
                "expect_version": version,
                "operations": [{"op": "deps_add", "target": blocker}],
            }))),
        )
        .await?;
    assert!(!add.is_error.unwrap_or(false), "{}", first_text(&add));
    let version = mcp_issue_version(&client, &blocked).await;
    let start = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": blocked,
                "expect_version": version,
                "status": "in_progress",
            }))),
        )
        .await?;
    assert!(!start.is_error.unwrap_or(false), "{}", first_text(&start));

    let nask_yaml = root.join(".nask").join("nask.yaml");
    let base = fs::read_to_string(&nask_yaml)?;

    for candidate in [
        "closeGating: block\n",
        "CLOSE_GATING: block\n",
        "CLOSE-GATING: block\n",
        "close_GATING: block\n",
        "CLOSE_gating: block\n",
        "foo:\n  - close_gating: block\n",
        "archive:\n  - close_gating: block\n",
        "archive:\n  archive_statuses:\n    - close_gating: block\n",
    ] {
        fs::write(&nask_yaml, format!("{base}{candidate}"))?;

        let check = client
            .call_tool(
                CallToolRequestParams::new("config")
                    .with_arguments(args(&json!({"action": "check"}))),
            )
            .await?;
        let checked = first_text(&check);
        assert!(
            checked.contains("close_gating"),
            "{candidate:?}: config check is loud: {checked}"
        );

        let version = mcp_issue_version(&client, &blocked).await;
        let refused = client
            .call_tool(
                CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                    "id": blocked,
                    "expect_version": version,
                    "close": "done",
                }))),
            )
            .await?;
        assert!(
            refused.is_error.unwrap_or(false),
            "{candidate:?}: a guard-shaped key never falls open: {}",
            first_text(&refused)
        );
        let text = first_text(&refused);
        assert!(text.contains("close_gating"), "{candidate:?}: {text}");
        let vault = Vault::discover(&root)?;
        assert_eq!(
            nask_core::issue::read_issue(&vault, &blocked)?.status,
            nask_core::issue::IssueStatus::InProgress,
            "{candidate:?}: the refusal wrote nothing"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_links_reports_forward_backlinks_orphan_dangling() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("doc-links"), "TEST")?).await;
    let alpha = create_doc(
        &client,
        "doc",
        "Alpha",
        "see [[bravo]] and [[ghost-target]]",
    )
    .await?;
    let _bravo = create_doc(&client, "doc", "Bravo", "plain").await?;
    create_doc(&client, "doc", "Charlie", "plain").await?;
    let _delta = create_doc(&client, "doc", "Delta", "links [[alpha]]").await?;

    let links = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": alpha, "view": "links"}))),
        )
        .await?;
    assert!(!links.is_error.unwrap_or(false), "{}", first_text(&links));
    let json = links.structured_content.expect("structured content");
    assert_eq!(json["view"], "links");
    assert_eq!(json["id"], alpha);
    assert_eq!(json["title"], "Alpha");
    assert_eq!(
        json["forward"],
        serde_json::json!(["docs/knowledge/bravo.md"])
    );
    assert_eq!(
        json["backlinks"],
        serde_json::json!(["docs/knowledge/delta.md"])
    );
    assert_eq!(json["orphans"], serde_json::json!(false));
    assert_eq!(json["dangling"], serde_json::json!(["ghost-target"]));

    // The orphan reports orphans: true with empty lists.
    let charlie_links = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "charlie",
                "view": "links"
            }))),
        )
        .await?;
    assert!(
        !charlie_links.is_error.unwrap_or(false),
        "{}",
        first_text(&charlie_links)
    );
    let charlie_json = charlie_links
        .structured_content
        .expect("structured content");
    assert_eq!(charlie_json["orphans"], serde_json::json!(true));
    assert_eq!(charlie_json["forward"], serde_json::json!([]));
    assert_eq!(charlie_json["backlinks"], serde_json::json!([]));

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_links_missing_doc_errors() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("doc-links-missing"), "TEST")?).await;

    let links = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "no-such-doc-xyz",
                "view": "links"
            }))),
        )
        .await?;
    assert!(
        links.is_error.unwrap_or(false),
        "missing doc must error: {}",
        first_text(&links)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_comment_add_list_roundtrip_with_reply() -> anyhow::Result<()> {
    let root = temp_vault_with_actor("issue-comments", "mcp-commenter");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Commented issue",
                "body": "stuff\n"
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Deterministic author for the comment (the chain's NASK_ACTOR
    // stage; the same pattern as doc_comment_add's test).

    let version = mcp_issue_version(&client, &id).await;

    let added = call_comments(
        &client,
        json!({"target": &id, "op": "add", "body": "First question", "expect_version": version}),
    )
    .await?;
    assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
    let added_json = added.structured_content.expect("structured content");
    assert_eq!(added_json["comment"]["id"], "c1", "{added_json}");
    assert_eq!(
        added_json["comment"]["author"], "mcp-commenter",
        "{added_json}"
    );
    let version = added_json["version"].as_str().expect("version").to_string();

    let replied = call_comments(
        &client,
        json!({
            "target": &id,
            "op": "add",
            "body": "Good answer",
            "reply_to": "c1",
            "expect_version": version,
        }),
    )
    .await?;
    assert!(
        !replied.is_error.unwrap_or(false),
        "{}",
        first_text(&replied)
    );
    let replied_json = replied.structured_content.expect("structured content");
    assert_eq!(replied_json["comment"]["id"], "c1-r1", "{replied_json}");

    let listed = client
        .call_tool(
            CallToolRequestParams::new("comments")
                .with_arguments(args(&json!({"target": id, "op": "list"}))),
        )
        .await?;
    assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
    let list_json = listed.structured_content.expect("structured content");
    let comments = list_json["comments"].as_array().expect("comments array");
    // Flat index-only listing: one entry per comment, bodies excluded.
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0]["id"], "c1");
    assert_eq!(comments[0].get("body"), None, "{list_json}");
    assert_eq!(comments[1]["id"], "c1-r1");
    assert_eq!(comments[1]["reply_to"], "c1", "{list_json}");

    // Bodies read back through `show`.
    let shown = call_comments(
        &client,
        json!({"target": &id, "op": "show", "comment_id": "c1"}),
    )
    .await?;
    let shown_json = shown.structured_content.expect("structured content");
    assert_eq!(
        shown_json["comment"]["body"], "First question",
        "{shown_json}"
    );
    assert_eq!(
        shown_json["comment"]["replies"][0]["body"], "Good answer",
        "{shown_json}"
    );

    // The file carries the threaded comment elements after ## History,
    // plus the explicit comment-added history entry.
    let vault = Vault::discover(&root).expect("discover vault");
    let issue_path = nask_core::issue::find_issue_path(&vault, &id).expect("find issue path");
    let file = fs::read_to_string(&issue_path)?;
    assert!(file.contains("## Comments"), "{file}");
    assert!(file.contains("### comment-c1"), "{file}");
    assert!(file.contains("#### comment-c1-r1"), "{file}");
    let history_idx = file.find("## History").expect("auto history");
    let comments_idx = file.find("## Comments").expect("comments section");
    assert!(
        history_idx < comments_idx,
        "History before Comments: {file}"
    );
    assert!(file.contains("comment added: c1"), "{file}");

    // Reply to a missing comment errors cleanly.
    let version = mcp_issue_version(&client, &id).await;
    let bad = call_comments(
        &client,
        json!({
            "target": &id,
            "op": "add",
            "body": "x",
            "reply_to": "c9",
            "expect_version": version,
        }),
    )
    .await?;
    assert!(bad.is_error.unwrap_or(false), "c9 must not resolve");
    assert!(
        first_text(&bad).contains("not found"),
        "{}",
        first_text(&bad)
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// `--field` MCP parity: doc_create / issue_create carry a
// `fields` map; reserved keys are rejected; declared mandatory issue
// fields are enforced
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doc_create_fields_map_sets_frontmatter() -> anyhow::Result<()> {
    let root = temp_vault("doc-fields");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Fielded",
                "fields": { "owner": "alice", "sprint": 12 }
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let text = fs::read_to_string(doc_path(&root, "fielded"))?;
    assert!(text.contains("owner: \"alice\""), "{text}");
    assert!(text.contains("sprint: 12"), "{text}");

    // A reserved key in the map is a loud tool error.
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Hijacked",
                "fields": { "title": "x" }
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "reserved key must error"
    );
    let message = first_text(&rejected);
    assert!(message.contains("reserved"), "{message}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_fields_map_roundtrip() -> anyhow::Result<()> {
    let root = temp_vault("issue-fields");
    // Declare a mandatory int field, then drive it through the map.
    fs::write(
        root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\nissue_fields:\n  sprint:\n    kind: mandatory\n    field_type: int\n",
    )?;
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // Without the declared mandatory field → loud error.
    let missing = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Ship it"
            }))),
        )
        .await?;
    assert!(
        missing.is_error.unwrap_or(false),
        "must error without sprint"
    );
    let message = first_text(&missing);
    assert!(
        message.contains("missing mandatory field(s): sprint"),
        "{message}"
    );

    // With the field → creates; the file carries it.
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Ship it",
                "fields": { "sprint": 12, "triage_marker": "keep" }
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    let id = created_json["id"].as_str().expect("issue id").to_string();
    let issue_dir = fs::read_dir(root.join("issues/open"))?;
    let file = issue_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .expect("issue file");
    let text = fs::read_to_string(&file)?;
    assert!(text.contains("sprint: 12"), "{text}");
    assert!(text.contains("triage_marker: \"keep\""), "{text}");

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Birth-state priority/labels on `issue_create`: typed
// params on the wire, applied as birth state in the constructor — no
// synthetic update history; the fields map stays closed to the
// tracker-owned keys, with a transport-neutral rejection message.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn issue_create_sets_birth_priority_and_labels() -> anyhow::Result<()> {
    let root = temp_vault("create-birth-state");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = bounded_call(
        "issue_create_sets_birth_priority_and_labels/create",
        &client,
        CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
            "title": "Flaky suite",
            "priority": "Low",
            "label": ["ci", "flaky"]
        }))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let summary = created.structured_content.expect("issue summary");
    assert_eq!(summary["priority"], "Low", "{summary}");
    assert_eq!(summary["labels"], json!(["ci", "flaky"]), "{summary}");

    // The on-disk frontmatter is born with the values and the History
    // carries no synthetic update entries.
    let id = summary["id"].as_str().expect("issue id").to_string();
    let version = summary["version"].as_str().expect("version").to_string();
    let issue_dir = fs::read_dir(root.join("issues/open"))?;
    let file = issue_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .expect("issue file");
    let text = fs::read_to_string(&file)?;
    assert!(text.contains("priority: \"Low\""), "{text}");
    assert!(text.contains("flaky"), "{text}");
    assert!(
        !text.contains("priority: \"PriorityUnassigned\" -> \"Low\""),
        "{text}"
    );
    assert!(!text.contains("label: +"), "{text}");

    // Version-from-birth: the response token is the token of the
    // persisted bytes.
    assert_eq!(
        read_version(&client, &id).await?,
        version,
        "the create-returned version must match the persisted bytes"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_accepts_label_as_single_string() -> anyhow::Result<()> {
    // The `label` param mirrors `issue_update`'s string-or-vec tolerance.
    let root = temp_vault("create-birth-label-str");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = bounded_call(
        "issue_create_accepts_label_as_single_string/create",
        &client,
        CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
            "title": "Single label",
            "label": "ci"
        }))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let summary = created.structured_content.expect("issue summary");
    assert_eq!(summary["labels"], json!(["ci"]), "{summary}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_birth_labels_are_searchable_via_tags() -> anyhow::Result<()> {
    // The labels born on an issue are member-matchable
    // through `tags:<label>` (the index aliases issues' `labels`
    // frontmatter into the `tags` field — no index change; this is the
    // regression guard for the create→search round trip).
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("create-birth-tags"), "TEST")?).await;
    let created = bounded_call(
        "issue_create_birth_labels_are_searchable_via_tags/create",
        &client,
        CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
            "title": "Index the flaky suite",
            "priority":"PriorityUnassigned",
            "label": ["ci", "flaky"]
        }))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );

    for query in ["tags:flaky", "tags:ci"] {
        let result = bounded_call(
            "issue_create_birth_labels_are_searchable_via_tags/search",
            &client,
            CallToolRequestParams::new("search").with_arguments(args(
                &json!({"query": query, "scope": "issues", "limit": 10}),
            )),
        )
        .await?;
        assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
        let content = result.structured_content.expect("structured content");
        let hits = content["hits"].as_array().expect("hits array");
        assert_eq!(
            hits.len(),
            1,
            "{query} must hit the labeled issue: {hits:?}"
        );
        assert_eq!(hits[0]["title"], "Index the flaky suite");
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_birth_priority_out_of_set_errors() -> anyhow::Result<()> {
    let root = temp_vault("create-birth-priority");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // A string outside the named set is a loud rejection naming the set.
    let rejected = bounded_call(
        "issue_create_birth_priority_out_of_set_errors/create",
        &client,
        CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
            "title": "Bad priority",
            "priority": "Bogus"
        }))),
    )
    .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "an out-of-set priority must error"
    );
    let message = first_text(&rejected);
    assert!(
        ["High", "Medium", "Low", "PriorityUnassigned"]
            .iter()
            .all(|value| message.contains(value)),
        "the rejection names the set: {message}"
    );

    // The retired numeric shape is a loud transport rejection too.
    let numeric = bounded_call(
        "issue_create_birth_priority_out_of_set_errors/create-numeric",
        &client,
        CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
            "title": "Numeric priority",
            "priority": 4
        }))),
    )
    .await?;
    assert!(
        numeric.is_error.unwrap_or(false),
        "a numeric priority must error"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn issue_create_fields_map_rejects_tracker_owned_keys_transport_neutrally()
-> anyhow::Result<()> {
    // Ownership is intact: the raw fields map still rejects the
    // tracker-owned keys even though typed birth-state params exist.
    // The message names the typed parameters and never the CLI flag
    // (transport-neutral).
    let root = temp_vault("create-fields-tracker-owned");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    for (key, value) in [
        ("labels", json!(["ci", "flaky"])),
        ("priority", json!("High")),
    ] {
        let rejected = bounded_call(
            "issue_create_fields_map_rejects_tracker_owned_keys_transport_neutrally/create",
            &client,
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Hijacked",
                "fields": { key: value }
            }))),
        )
        .await?;
        assert!(
            rejected.is_error.unwrap_or(false),
            "fields.{key} must be rejected"
        );
        let message = first_text(&rejected);
        assert!(message.contains("tracker-owned"), "{message}");
        assert!(
            message.contains("typed priority/label parameters"),
            "the priority/labels rejection must name the typed params: {message}"
        );
        assert!(
            !message.contains("--field"),
            "the CLI flag name must not reach MCP clients: {message}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Same-doc parallel writes must be serialized per target path
// ---------------------------------------------------------------------------

/// The acceptance test: N (>= 5) parallel `doc_*` writes on the
/// SAME doc must all land with structural integrity — no element inside
/// another block/list, the file parseable, and NO duplicate same-second
/// History entries — when each caller follows the agent pattern
/// (read → mutate → on-stale re-read → retry). This is the exact
/// round-2 scramble surface (a code block inside the History list,
/// callouts stacked under Related, History +N duplicate same-second
/// entries): six concurrent mutations — a section add, three Related
/// adds (issue/doc/uri), a wikilink add, and a details add — racing on
/// one doc.
///
/// The server-level serialization under test is target-then-vault: the
/// per-target lock serializes same-doc read-modify-write cycles, and the
/// canonical checked write seains re-read under the per-target flock
/// and reject a stale caller token loudly instead of interleaving.
/// Whatever the reachable interleaving, the final file must be
/// structurally sound and the History must carry exactly one entry per
/// applied mutation — duplicate timestamps are the stale-reappend
/// signature the server must never produce.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn concurrent_same_doc_writes_serialize_without_scramble() -> anyhow::Result<()> {
    // The wikilink arm rides the unified `edit` element-op seam — same
    // read → op → on-stale re-read retry agent pattern, same per-op
    // verdicts on rejection.
    async fn edit_element_with_retry(
        client: &Client,
        id: &str,
        op: serde_json::Value,
    ) -> anyhow::Result<rmcp::model::CallToolResult> {
        let mut version = read_version(client, id).await?;
        for _ in 0..25 {
            let result = call_edit_elements(client, id, &version, json!([op]), false).await?;
            if !result.is_error.unwrap_or(false) {
                return Ok(result);
            }
            version = read_version(client, id).await?;
        }
        anyhow::bail!("edit element op never landed")
    }

    let root = temp_vault("same-doc-scramble");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Scramble target",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // A second doc so the wikilink target resolves (wikilinks resolve by
    // file stem).
    let other = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Other doc",
            }))),
        )
        .await?;
    assert!(!other.is_error.unwrap_or(false), "{}", first_text(&other));

    // Issue target for the Related entry.
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Related issue"
            }))),
        )
        .await?;
    assert!(!issue.is_error.unwrap_or(false), "{}", first_text(&issue));
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Borrows for the raced related_add ops (the doc id clones live
    // across the join).
    let raced_doc_a = id.clone();
    let raced_doc_b = id.clone();

    // Agent-style call: read the doc's current version, then invoke the
    // mutator; a stale token (a concurrent writer won the race) is
    // flagged and retried with a fresh read — the documented pattern.

    let (r0, r1, r2, r3, r4, r5) = tokio::join!(
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "section_add",
                "position": "end",
                "content": "# Section 0\ncontent-0\n",
            }),
        ),
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "details_add",
                "summary": "raced details",
                "content": "raced body",
            }),
        ),
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "wikilink_add",
                "target": "other-doc",
                "path": ["Scramble target", "Summary"],
            }),
        ),
        edit_element_with_retry(
            &client,
            &raced_doc_a,
            json!({
                "op": "related_add",
                "issue": issue_id,
                "label": "raced issue",
            }),
        ),
        edit_element_with_retry(
            &client,
            &raced_doc_b,
            json!({
                "op": "related_add",
                "doc": "docs/knowledge/other-doc.md",
            }),
        ),
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "related_add",
                "uri": "https://example.com/raced",
                "label": "raced uri",
            }),
        ),
    );
    for (i, result) in [r0, r1, r2, r3, r4, r5].into_iter().enumerate() {
        let result = result.unwrap_or_else(|err| panic!("mutation {i} request: {err}"));
        assert!(
            !result.is_error.unwrap_or(false),
            "call {i} failed: {}",
            first_text(&result)
        );
    }

    // Every artifact must be present — no lost update. (The section
    // block self-canonicalizes, so the inserted heading carries the
    // blank line below it.)
    let file = fs::read_to_string(doc_path(&root, "scramble-target"))?;
    assert!(
        file.contains("# Section 0\n\ncontent-0\n"),
        "section lost or torn: {file}"
    );
    assert!(file.contains("raced details"), "details block lost: {file}");
    assert!(file.contains("[[other-doc]]"), "wikilink lost: {file}");
    assert!(
        file.contains(&format!("[[{issue_id}|raced issue]]")),
        "issue related lost: {file}"
    );
    assert!(
        file.contains("https://example.com/raced"),
        "uri related lost: {file}"
    );

    // The file must parse, and no element may sit inside another
    // element/block (the structural-scramble signature: a code block inside
    // the History list, callouts stacked under Related, a section inside
    // another section).
    let document = Document::parse(&file).expect("file must stay parseable");
    assert!(!document.body.is_empty(), "body must not be empty");

    // Structural integrity of `## Related`: the three entries form ONE
    // contiguous entry run directly under the heading's own leading
    // content (the template `<!-- ... -->` comments) — no foreign
    // element (details block, code fence, heading) may sit between the
    // heading/comment block and the entries, nor between entries
    // (the entry lines belong to the section; a foreign line
    // between them corrupts the list). Content appended AFTER the entry
    // run (a details block, a later section) is the linearizable
    // append-order placement — a serial execution in the same order
    // produces the same file — so the checked region is
    // heading → last entry, never the whole section range.
    let headings = nask_core::parse::flat_headings(&document.body);
    let related = headings
        .iter()
        .find(|heading| heading.level == 2 && heading.title == "Related")
        .expect("template must carry ## Related");
    let section_body = &document.body[related.start..related.end];
    let expected: Vec<&str> = section_body
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .collect();
    assert_eq!(
        expected.len(),
        3,
        "Related must hold exactly 3 entries: {section_body:?}\n{file}"
    );
    // Exactly the three entry lines, no duplicates, no substitutes.
    let expected_entries = [
        "- [Other doc](./other-doc.md)",
        &format!("- [[{issue_id}|raced issue]]")[..],
        "- [raced uri](https://example.com/raced)",
    ];
    for bullet in &expected {
        assert!(
            expected_entries.contains(bullet),
            "unexpected or duplicated entry line under Related: {bullet:?}\n{file}"
        );
    }

    // Walk the section from the heading in three phases: (0) before the
    // entries — blanks, the heading line, and the template's comment
    // guidance only; (1) the entry run — entry bullets only (blank lines
    // inside a list are legal markdown, allowed); (2) after the entry
    // run — a details block or later section is the linearizable
    // append-order placement (a serial execution in the same order
    // produces the same file), allowed, but an ENTRY after a foreign
    // line is the split-list scramble signature, and no template
    // comment line may follow the entries.
    let mut phase = 0;
    let mut entry_index = 0;
    for line in section_body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let is_entry = line.trim_start().starts_with("- ");
        match phase {
            0 => {
                if line.starts_with("## Related") || line.trim_start().starts_with("<!--") {
                    continue;
                }
                phase = 1;
            }
            1 => {
                if is_entry {
                    entry_index += 1;
                    assert!(
                        entry_index <= 3,
                        "more than 3 entries in the run: {line:?}\n{file}"
                    );
                    continue;
                }
                // Foreign content directly after the last entry: the run
                // is complete here.
                phase = 2;
            }
            _ => {}
        }
        if phase == 2 {
            assert!(
                !is_entry,
                "entry run split by a foreign line: {line:?}\n{file}"
            );
            assert!(
                !line.trim_start().starts_with("<!--"),
                "template comment after the entry run: {line:?}\n{file}"
            );
            continue;
        }
        assert!(
            is_entry,
            "foreign content before the first Related entry: {line:?}\n{file}"
        );
        entry_index += 1;
        assert!(
            entry_index <= 3,
            "more than 3 entries in the run: {line:?}\n{file}"
        );
    }
    assert_eq!(
        entry_index, 3,
        "entry run incomplete under Related: {section_body:?}\n{file}"
    );

    // Element integrity: every `<details>` block is a
    // complete closed pair — no stray `</details>`, the raced-details
    // block intact with its content, and the managed History fold the
    // only managed block. A torn element (opened without its close, or
    // History entries wrapped inside a stray close) is the round-1
    // scramble signature.
    let scan = nask_core::details::details_blocks(&document.body);
    assert!(
        scan.stray_closes.is_empty(),
        "stray </details> in the file: {:?}\n{file}",
        scan.stray_closes
    );
    let raced: Vec<_> = scan
        .blocks
        .iter()
        .filter(|block| block.summary == "raced details")
        .collect();
    assert_eq!(
        raced.len(),
        1,
        "exactly one raced details block: {}\n{file}",
        scan.blocks.len()
    );
    assert!(
        raced[0].closed,
        "raced details block must be closed\n{file}"
    );
    assert_eq!(
        raced[0].content.trim(),
        "raced body",
        "raced details content torn: {:?}\n{file}",
        raced[0].content
    );

    // History integrity: the managed fold contains exactly the
    // `## History` heading and the entry bullets — no other element
    // (code fence, details block) inside the History list.
    let folded = nask_core::fold::folded_managed_sections(&document.body);
    let history_fold = folded
        .iter()
        .find(|folded| folded.section == nask_core::target::ManagedSection::History)
        .expect("History fold must exist");
    let history_block = scan
        .blocks
        .iter()
        .find(|block| block.start == history_fold.start)
        .expect("History fold must have a details block");
    let history_content = &document.body[history_block.content_start..history_block.content_end];
    for line in history_content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_heading = trimmed == "## History";
        let is_bullet = trimmed.starts_with("- ") && !trimmed.starts_with("- [");
        assert!(
            is_heading || is_bullet,
            "foreign content inside the History section: {line:?}\n{file}"
        );
    }

    // History: exactly one entry per applied mutation — six mutations
    // → six `- <ts> updated` entries, and NO duplicate same-second
    // timestamps (the stale-reappend signature).
    let updated_entries: Vec<&str> = file
        .lines()
        .filter(|line| line.starts_with("- ") && line.ends_with(" updated"))
        .collect();
    assert_eq!(
        updated_entries.len(),
        6,
        "history entries lost or duplicated under concurrency: {file}"
    );
    let timestamps: Vec<&str> = updated_entries
        .iter()
        .map(|line| {
            line.trim_start_matches("- ")
                .split_once(' ')
                .map_or("", |(at, _)| at)
        })
        .collect();
    let mut distinct = timestamps.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        timestamps.len(),
        "duplicate same-second History entries under concurrency: {timestamps:?}\n{file}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Five concurrent `doc_section_add` calls using one caller snapshot may
/// apply at most once: the first serialized writer succeeds and the others
/// reject the stale token without writing. Regression for the mandatory
/// version contract and target serialization.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_doc_section_adds_reject_stale_snapshots() -> anyhow::Result<()> {
    let root = temp_vault("same-doc-sections");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Race target",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let version = read_version(&client, &id).await?;

    // Fire five parallel section-add element-op batches on the same doc
    // with the same snapshot token (the folded
    // `section_add` op of `edit`). Target serialization makes exactly one
    // write valid; every later call must observe the changed version and
    // fail before its structural target is resolved or its bytes are
    // written.
    // Owned clones for the concurrent borrows inside `tokio::join!`.
    let (id0, v0) = (id.clone(), version.clone());
    let (id1, v1) = (id.clone(), version.clone());
    let (id2, v2) = (id.clone(), version.clone());
    let (id3, v3) = (id.clone(), version.clone());
    let (r0, r1, r2, r3, r4) = tokio::join!(
        call_edit_elements(
            &client,
            &id0,
            &v0,
            json!([{"op": "section_add", "position": "end", "content": "# Section 0\ncontent-0\n"}]),
            false
        ),
        call_edit_elements(
            &client,
            &id1,
            &v1,
            json!([{"op": "section_add", "position": "end", "content": "# Section 1\ncontent-1\n"}]),
            false
        ),
        call_edit_elements(
            &client,
            &id2,
            &v2,
            json!([{"op": "section_add", "position": "end", "content": "# Section 2\ncontent-2\n"}]),
            false
        ),
        call_edit_elements(
            &client,
            &id3,
            &v3,
            json!([{"op": "section_add", "position": "end", "content": "# Section 3\ncontent-3\n"}]),
            false
        ),
        call_edit_elements(
            &client,
            &id,
            &version,
            json!([{"op": "section_add", "position": "end", "content": "# Section 4\ncontent-4\n"}]),
            false
        ),
    );
    let mut successes = 0;
    let mut stale_errors = 0;
    for (i, result) in [r0, r1, r2, r3, r4].into_iter().enumerate() {
        let result = result.unwrap_or_else(|_| panic!("section_add {i} request"));
        if result.is_error.unwrap_or(false) {
            assert!(
                first_text(&result).contains("stale"),
                "call {i}: {}",
                first_text(&result)
            );
            stale_errors += 1;
        } else {
            successes += 1;
        }
    }
    assert_eq!(successes, 1, "one caller snapshot may apply once");
    assert_eq!(stale_errors, 4, "all later callers must be stale");

    // Exactly one section must be present — no stale caller may write.
    let file = fs::read_to_string(doc_path(&root, "race-target"))?;
    let present = (0..5)
        .filter(|i| file.contains(&format!("# Section {i}\n\ncontent-{i}\n")))
        .count();
    assert_eq!(present, 1, "only the valid snapshot write may land: {file}");
    // Structural integrity: exactly one Section heading survives (the
    // level is the predictable position:end level — so
    // the count is level-agnostic; the point is that no stale caller
    // nested or duplicated a section).
    let document = Document::parse(&file).expect("file must stay parseable");
    let headings = nask_core::parse::flat_headings(&document.body);
    let section_titles: Vec<&str> = headings
        .iter()
        .filter(|heading| heading.title.starts_with("Section "))
        .map(|heading| heading.title.as_str())
        .collect();
    assert_eq!(section_titles.len(), 1, "one section heading: {file:?}");

    teardown(server_handle, client).await;
    Ok(())
}

/// Five concurrent `comments {op: add}` calls on the same doc must
/// produce five distinct comment ids (c1..c5) and five distinct History
/// entries — a stale-snapshot race re-appends from the old body and
/// duplicates ids / drops entries. The History +N duplicate
/// same-second entries) case: the contract requires a fresh
/// caller `version` per mutation — concurrent writers serialize at the
/// lock but only the first wins the snapshot. The agent pattern is
/// read → write → on-stale re-read → write again; the helper applies
/// that pattern and asserts every comment lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_doc_comment_adds_stay_distinct() -> anyhow::Result<()> {
    async fn comment_with_retry(
        client: &Client,
        id: &str,
        body: &str,
    ) -> anyhow::Result<rmcp::model::CallToolResult> {
        let mut version = read_version(client, id).await?;
        for _ in 0..5 {
            let result = call_comments(
                client,
                json!({"target": id, "op": "add", "body": body, "expect_version": version}),
            )
            .await?;
            if !result.is_error.unwrap_or(false) {
                return Ok(result);
            }
            version = read_version(client, id).await?;
        }
        anyhow::bail!("comments add never landed for body={body:?}")
    }

    let root = temp_vault("same-doc-comments");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Comment race",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let (r0, r1, r2, r3, r4) = tokio::join!(
        comment_with_retry(&client, &id, "comment zero"),
        comment_with_retry(&client, &id, "comment one"),
        comment_with_retry(&client, &id, "comment two"),
        comment_with_retry(&client, &id, "comment three"),
        comment_with_retry(&client, &id, "comment four"),
    );
    for (i, result) in [r0, r1, r2, r3, r4].into_iter().enumerate() {
        let result = result.unwrap_or_else(|_| panic!("comment_add {i} request"));
        assert!(
            !result.is_error.unwrap_or(false),
            "call {i} failed: {}",
            first_text(&result)
        );
    }

    // All five comments landed, each with a distinct id — a lost update
    // duplicates an id (stale snapshot re-appends from the old body).
    let file = fs::read_to_string(doc_path(&root, "comment-race"))?;
    for (i, body) in [
        "comment zero",
        "comment one",
        "comment two",
        "comment three",
        "comment four",
    ]
    .iter()
    .enumerate()
    {
        assert!(file.contains(body), "comment {i} was lost: {file}");
    }
    // Distinct ids: parse every assigned id out of the persisted section's
    // element headings (the folded report carries the id in its detail
    // phrase; the file is the persistence truth).
    let comment_ids: Vec<String> = file
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix("### comment-")?;
            (!rest.contains(' ')).then(|| rest.to_string())
        })
        .collect();
    let comment_ids: Vec<&str> = comment_ids.iter().map(String::as_str).collect();
    let mut distinct: Vec<&str> = comment_ids.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        5,
        "comment ids duplicated by a stale-snapshot race: {comment_ids:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Five concurrent MIXED mutations on the same doc — a code block, a
/// comment, a callout, a wikilink, and a details block — must all land
/// with no lost update: every artifact is present, the file stays
/// parseable, and every mutation recorded its History entry (a
/// stale-snapshot race drops entries and whole edits — the
/// symptom mix). The contract now requires a fresh caller
/// `version` per mutation; concurrent writers with the SAME token
/// serialize at the lock and only the first wins. The agent pattern
/// is read → write → on-stale re-read → write again. The block add
/// targets `Summary` explicitly: an end-of-document append would race
/// the comment section being created at the same end, where the
/// code-block guard refuses a landing inside the comments span once
/// the comment wins — a legal refusal, not a lost update. (This
/// covers element wrappers only — `doc_related_add` is out of scope.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_doc_mixed_mutations_stay_structured() -> anyhow::Result<()> {
    // One target, five concurrent writers: each round's winner
    // invalidates every other writer's token, so a writer can lose
    // several rounds in a row. The budget outlasts a full stampede, the
    // yield returns the losing writer's slot to the runtime, and only
    // the stale-CAS class is retried — every other rejection is the
    // operation's real verdict and surfaces at once.
    async fn edit_element_with_retry(
        client: &Client,
        id: &str,
        op: serde_json::Value,
    ) -> anyhow::Result<rmcp::model::CallToolResult> {
        const MAX_ATTEMPTS: u32 = 20;
        const DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
        let started = std::time::Instant::now();
        let mut version = read_version(client, id).await?;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let result = call_edit_elements(client, id, &version, json!([op]), false).await?;
            if !result.is_error.unwrap_or(false) {
                return Ok(result);
            }
            let rejection = first_text(&result);
            let stale = rejection.contains("you sent") && rejection.contains("current is");
            if !stale {
                anyhow::bail!("edit element op rejected after {attempts} attempt(s): {rejection}");
            }
            if attempts >= MAX_ATTEMPTS || started.elapsed() >= DEADLINE {
                anyhow::bail!(
                    "edit element op still stale after {attempts} attempts in {:?}: {rejection}",
                    started.elapsed()
                );
            }
            version = read_version(client, id).await?;
            tokio::task::yield_now().await;
        }
    }

    /// The comment-write racer: `comments {op: add}` with the same
    /// stale-retry pattern (the comment tool's own token gate).
    async fn comment_add_with_retry(
        client: &Client,
        id: &str,
        body: &str,
    ) -> anyhow::Result<rmcp::model::CallToolResult> {
        const MAX_ATTEMPTS: u32 = 20;
        const DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
        let started = std::time::Instant::now();
        let mut version = read_version(client, id).await?;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let result = call_comments(
                client,
                json!({"target": id, "op": "add", "body": body, "expect_version": version}),
            )
            .await?;
            if !result.is_error.unwrap_or(false) {
                return Ok(result);
            }
            let rejection = first_text(&result);
            let stale = rejection.contains("you sent") && rejection.contains("current is");
            if !stale {
                anyhow::bail!("comments add rejected after {attempts} attempt(s): {rejection}");
            }
            if attempts >= MAX_ATTEMPTS || started.elapsed() >= DEADLINE {
                anyhow::bail!(
                    "comments add still stale after {attempts} attempts in {:?}: {rejection}",
                    started.elapsed()
                );
            }
            version = read_version(client, id).await?;
            tokio::task::yield_now().await;
        }
    }

    let root = temp_vault("same-doc-mixed");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Mixed race",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let raced_id = id.clone();

    // A second doc so the wikilink target resolves (wikilinks resolve by
    // file stem; "other-doc" -> docs/other-doc.md).
    let other = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Other doc",
            }))),
        )
        .await?;
    assert!(!other.is_error.unwrap_or(false), "{}", first_text(&other));

    // Five concurrent element ops with stale-retry (the helper above):
    // mandatory-version rejections re-read and retry.
    let (r0, r1, r2, r3, r4) = tokio::join!(
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "codeblock_add",
                "lang": "rust",
                "content": "fn raced() {}",
                "path": ["Mixed race", "Summary"]
            }),
        ),
        comment_add_with_retry(&client, &raced_id, "raced comment"),
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "callout_add",
                "kind": "NOTE",
                "text": "raced callout",
                "path": ["Mixed race", "Summary"]
            }),
        ),
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "wikilink_add",
                "target": "other-doc",
                "path": ["Mixed race", "Summary"]
            }),
        ),
        edit_element_with_retry(
            &client,
            &id,
            json!({
                "op": "details_add",
                "summary": "raced details",
                "content": "raced body"
            }),
        ),
    );
    for (i, result) in [r0, r1, r2, r3, r4].into_iter().enumerate() {
        let result = result.unwrap_or_else(|err| panic!("mutation {i} request: {err}"));
        assert!(
            !result.is_error.unwrap_or(false),
            "call {i} failed: {}",
            first_text(&result)
        );
    }

    // Every artifact must be present — no lost update.
    let file = fs::read_to_string(doc_path(&root, "mixed-race"))?;
    assert!(file.contains("fn raced() {}"), "code block lost: {file}");
    assert!(file.contains("raced comment"), "comment lost: {file}");
    assert!(
        file.contains("> [!NOTE]\n> raced callout"),
        "callout lost or torn: {file}"
    );
    assert!(file.contains("[[other-doc]]"), "wikilink lost: {file}");
    assert!(file.contains("raced details"), "details block lost: {file}");

    // The file stays parseable, and every mutation recorded its History
    // entry — a stale-snapshot race drops entries (and whole edits).
    let document = Document::parse(&file).expect("file must stay parseable");
    assert!(!document.body.is_empty(), "body must not be empty");
    let updated_entries = file
        .lines()
        .filter(|line| line.starts_with("- ") && line.ends_with(" updated"))
        .count();
    assert_eq!(
        updated_entries, 5,
        "history entries lost under concurrency: {file}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Read-side version-token contract.
//
// Every read-side MCP tool that returns a doc or issue body MUST carry
// the SHA-256 version token. Reading is a snapshot: callers MUST NOT
// supply a version on read. The tests prove the contract for
// `doc_read`, the body-content read tools, and the end-to-end
// read → version → mutate loop through MCP.
// ---------------------------------------------------------------------------

/// `read` (view = full — the `doc_read` fold successor) carries the
/// SHA-256 version token matching
/// `edit_batch::version_for(to_markdown())` of the on-disk file.
#[tokio::test(flavor = "current_thread")]
async fn read_full_view_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-read-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Read version MCP",
            "body": "# Read version MCP\n\nbody\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
                "view": "full",
            }))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let parsed = read.structured_content.expect("read full view");
    let version = parsed["version"]
        .as_str()
        .expect("read must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");
    let path_str = parsed["path"]
        .as_str()
        .expect("doc_read must carry path")
        .to_string();
    let on_disk = std::fs::read_to_string(vault.root.join(&path_str)).unwrap();
    let expected = nask_core::edit_batch::version_for(&on_disk);
    assert_eq!(version, expected, "version must match on-disk bytes");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `read` (view = toc) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn read_toc_view_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-toc-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Toc version MCP",
            "body": "# Toc version MCP\n\n## Alpha\n\nfirst\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let toc = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
                "view": "toc",
            }))),
        )
        .await?;
    assert!(!toc.is_error.unwrap_or(false), "{}", first_text(&toc));
    let parsed = toc.structured_content.expect("toc view");
    let version = parsed["version"]
        .as_str()
        .expect("toc view must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `read` (view = section) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn read_section_view_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-section-read-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Section read MCP",
            "body": "# Section read MCP\n\n## Alpha\n\nfirst\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
                "view": "section",
                "section": ["Section read MCP", "Alpha"],
            }))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let parsed = read.structured_content.expect("section view");
    let version = parsed["version"]
        .as_str()
        .expect("section view must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `read` (view = table) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn read_table_view_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-table-rows-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Table rows MCP",
            "body": "# Table rows MCP\n\n## Data\n\n| H1 | H2 |\n| --- | --- |\n| a | b |\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let rows = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
                "view": "table",
                "section": ["Table rows MCP", "Data"],
            }))),
        )
        .await?;
    assert!(!rows.is_error.unwrap_or(false), "{}", first_text(&rows));
    let parsed = rows.structured_content.expect("table view");
    let version = parsed["version"]
        .as_str()
        .expect("table view must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `elements` (link) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn elements_link_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-link-list-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Link list MCP",
            "body": "# Link list MCP\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\n[d](/d.md)\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let list = client
        .call_tool(CallToolRequestParams::new("elements").with_arguments(args(
            &json!({"target": doc_id, "view": "link", "section": ["Link list MCP", "Details"]}),
        )))
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let parsed = list.structured_content.expect("elements");
    let version = parsed["version"]
        .as_str()
        .expect("elements link listing must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `elements` (wikilink) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn elements_wikilink_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-wikilink-list-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let target = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Wikilink target",
            "body": "# Wikilink target\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(!target.is_error.unwrap_or(false), "{}", first_text(&target));
    let target_id = target.structured_content.expect("target")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Wikilink list MCP",
            "body": format!("# Wikilink list MCP\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\n[[{target_id}]]\n\n## Related\n\nr\n"),
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let list = client
        .call_tool(
            CallToolRequestParams::new("elements").with_arguments(args(&json!({"target": doc_id,
 "section": ["Wikilink list MCP", "Details"], "view": "wikilink"}))),
        )
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let parsed = list.structured_content.expect("elements");
    let version = parsed["version"]
        .as_str()
        .expect("elements wikilink listing must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `elements` (codeblock) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn elements_codeblock_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-codeblock-list-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Codeblock list MCP",
            "body": "# Codeblock list MCP\n\n```rust\nfn main(){}\n```\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let list = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": doc_id, "view": "codeblock"}))),
        )
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let parsed = list.structured_content.expect("elements");
    let version = parsed["version"]
        .as_str()
        .expect("elements codeblock listing must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `elements` (details) carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn elements_details_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-details-list-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Details list MCP",
            "body": "# Details list MCP\n\n<details><summary>s</summary>\n\nbody\n\n</details>\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let list = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": doc_id, "view": "details"}))),
        )
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let parsed = list.structured_content.expect("elements");
    let version = parsed["version"]
        .as_str()
        .expect("elements details listing must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `comments {op: show}` carries the SHA-256 version token — the
/// single-comment read path that replaced the retired element selector.
#[tokio::test(flavor = "current_thread")]
async fn comments_show_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-comment-show-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Comment show MCP",
            "body": "# Comment show MCP\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n\n## Comments\n\n```yaml\n- id: c1\n  author: alice\n  at: 2026-01-01T00:00:00Z\n  body: hello\n```\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let list = client
        .call_tool(CallToolRequestParams::new("comments").with_arguments(args(
            &json!({"target": doc_id, "op": "show", "comment_id": "c1"}),
        )))
        .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let parsed = list.structured_content.expect("comments show");
    let version = parsed["version"]
        .as_str()
        .expect("comments show must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `read` (view = meta — the frontmatter get/list fold successor)
/// carries the SHA-256 version token.
#[tokio::test(flavor = "current_thread")]
async fn read_meta_view_carries_sha256_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-frontmatter-get-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "FM get MCP",
            "body": "# FM get MCP\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let get = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
                "view": "meta",
            }))),
        )
        .await?;
    assert!(!get.is_error.unwrap_or(false), "{}", first_text(&get));
    let parsed = get.structured_content.expect("meta view");
    let version = parsed["version"]
        .as_str()
        .expect("meta view must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `read` (view = meta) carries the research-note category AND the
/// version token (the `doc_category_get` fold successor).
#[tokio::test(flavor = "current_thread")]
async fn read_meta_view_carries_category_and_version_token() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-doc-category-get-version");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Cat version MCP",
                "category": "standards",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let get = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
                "view": "meta",
            }))),
        )
        .await?;
    assert!(!get.is_error.unwrap_or(false), "{}", first_text(&get));
    let parsed = get.structured_content.expect("meta view");
    assert_eq!(parsed["category"], "standards", "{parsed}");
    let version = parsed["version"]
        .as_str()
        .expect("meta view must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// `read` (view = meta) serves a LIVE issue: identity, type, title,
/// status, the raw frontmatter inventory, and the version token — the
/// doc-side `category` stays absent.
#[tokio::test(flavor = "current_thread")]
async fn read_meta_view_serves_a_live_issue_with_the_raw_frontmatter_inventory()
-> anyhow::Result<()> {
    let dir = temp_vault("mcp-issue-meta");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Meta issue MCP",
                "priority": "High",
                "label": ["zeta"],
                "fields": {"sprint": 12},
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let issue_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let meta = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": issue_id,
                "view": "meta",
            }))),
        )
        .await?;
    assert!(!meta.is_error.unwrap_or(false), "{}", first_text(&meta));
    let parsed = meta.structured_content.expect("meta view");
    assert_eq!(parsed["view"], "meta");
    assert_eq!(parsed["id"], issue_id.as_str());
    assert_eq!(parsed["doc_type"], "task");
    assert_eq!(parsed["title"], "Meta issue MCP");
    assert_eq!(parsed["status"], "open");
    assert!(
        parsed.get("category").is_none(),
        "the issue meta payload carries no category: {parsed}"
    );
    let keys: Vec<&str> = parsed["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|field| field["key"].as_str().unwrap_or_default())
        .collect();
    assert!(
        keys.contains(&"id") && keys.contains(&"priority") && keys.contains(&"sprint"),
        "the raw inventory carries the issue fields: {keys:?}"
    );
    let version = parsed["version"].as_str().expect("version").to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
#[tokio::test(flavor = "current_thread")]
async fn read_version_then_mutate_succeeds_and_stale_fails_via_mcp() -> anyhow::Result<()> {
    let dir = temp_vault("mcp-read-version-mutate");
    let vault = Vault::discover(&dir).unwrap();
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc",
            "title": "Round trip MCP",
            "body": "# Round trip MCP\n\n## Summary\n\nfirst summary\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
        }))))
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Step 1: read → version.
    let read = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
            }))),
        )
        .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let token = read.structured_content.expect("read")["version"]
        .as_str()
        .unwrap()
        .to_string();

    // Step 2: mutate with the read token.
    let edit = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": token,
                "operations": [
                    {
                        "kind": "replace",
                        "range": [13, 13],
                        "text": "rewritten summary\n"
                    }
                ],
            }))),
        )
        .await?;
    assert!(!edit.is_error.unwrap_or(false), "{}", first_text(&edit));

    // Step 3: read the new token.
    let read2 = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": doc_id,
            }))),
        )
        .await?;
    let read2_json = read2.structured_content.clone().expect("read");
    let stale_token = read2_json["version"].as_str().unwrap().to_string();
    let path_str = read2_json["path"].as_str().unwrap().to_string();

    // Step 4: external edit while the caller holds the stale token.
    // Use the path returned by `read` so we land on the actual file
    // (slug-stemmed, possibly under a category subdir).
    let on_disk = std::fs::read_to_string(vault.root.join(&path_str)).unwrap();
    let external = on_disk.replace("rewritten summary", "external edit");
    std::fs::write(vault.root.join(&path_str), &external).unwrap();

    // Step 5: mutate with the now-stale token fails loudly.
    let stale = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": stale_token,
                "operations": [
                    {
                        "kind": "replace",
                        "range": [13, 13],
                        "text": "another rewrite\n"
                    }
                ],
            }))),
        )
        .await?;
    assert!(stale.is_error.unwrap_or(false), "stale edit must fail");
    let stderr = first_text(&stale);
    assert!(stderr.contains("stale"), "{stderr}");
    assert!(stderr.contains("re-read"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(vault.root.join(&path_str)).unwrap(),
        external
    );

    teardown(server_handle, client).await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Call the unified `edit` tool with typed element
/// operations (`{"op": "<tag>", ...}`) — the route every folded
/// frontmatter-family tool now takes.
async fn call_edit_elements(
    client: &Client,
    target: &str,
    version: &str,
    operations: serde_json::Value,
    dry_run: bool,
) -> anyhow::Result<rmcp::model::CallToolResult> {
    let result = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": target,
                "expect_version": version,
                "operations": operations,
                "dry_run": dry_run
            }))),
        )
        .await?;
    Ok(result)
}

/// Call the `comments` tool (the one door for comment content) with the
/// given arguments.
async fn call_comments(
    client: &Client,
    arguments: serde_json::Value,
) -> anyhow::Result<rmcp::model::CallToolResult> {
    let result = client
        .call_tool(CallToolRequestParams::new("comments").with_arguments(args(&arguments)))
        .await?;
    Ok(result)
}

/// The four folded
/// mutation tools are gone from the registry AND from the parity/gating
/// tables — removed names asserted ABSENT (the parity floor update).
#[test]
fn frontmatter_family_tools_removed_from_surface() {
    const FOLDED: &[&str] = &[
        "doc_frontmatter_set",
        "doc_frontmatter_set_json",
        "doc_frontmatter_remove",
        "doc_category_set",
    ];
    let tools = NaskServer::tool_router().list_all();
    let names: std::collections::BTreeSet<&str> =
        tools.iter().map(|tool| tool.name.as_ref()).collect();
    for name in FOLDED {
        assert!(
            !names.contains(name),
            "{name} must be gone from the MCP registry after the fold"
        );
    }
    for (_cli, tool) in PARITY {
        assert!(
            !FOLDED.contains(tool),
            "{tool} must be gone from the PARITY mapping after the fold"
        );
    }
    for (name, _) in nask_api::TOOL_ANNOTATIONS {
        assert!(
            !FOLDED.contains(name),
            "{name} must be gone from TOOL_ANNOTATIONS after the fold"
        );
    }
}

/// The ten folded
/// mutation tools are gone from the registry AND from the parity/gating
/// tables — removed names asserted ABSENT (the parity floor update);
/// the relationship ops are REACHABLE through `edit` (related/supersedes
/// on BOTH entities) and the comment pair through `comments`.
#[test]
fn relationships_family_tools_removed_and_ops_reachable() {
    const FOLDED: &[&str] = &[
        "doc_related_add",
        "doc_related_remove",
        "issue_related_add",
        "issue_related_remove",
        "doc_supersedes_add",
        "doc_supersedes_remove",
        "issue_supersedes_add",
        "issue_supersedes_remove",
        "doc_comment_add",
        "issue_comment_add",
    ];
    let tools = NaskServer::tool_router().list_all();
    let names: std::collections::BTreeSet<&str> =
        tools.iter().map(|tool| tool.name.as_ref()).collect();
    for name in FOLDED {
        assert!(
            !names.contains(name),
            "{name} must be gone from the MCP registry after the fold"
        );
    }
    for (_cli, tool) in PARITY {
        assert!(
            !FOLDED.contains(tool),
            "{tool} must be gone from the PARITY mapping after the fold"
        );
    }
    for (name, _) in nask_api::TOOL_ANNOTATIONS {
        assert!(
            !FOLDED.contains(name),
            "{name} must be gone from TOOL_ANNOTATIONS after the fold"
        );
    }
    // The 4 relationship op tags are reachable through the `edit` union;
    // the comment pair is NOT an edit-wire op — comment writes travel
    // through the `comments` tool alone.
    let edit_tool = tools.iter().find(|tool| tool.name == "edit").unwrap();
    let schema_value = serde_json::to_value(&edit_tool.input_schema).expect("schema serializes");
    let mut tags = Vec::new();
    collect_op_consts(&schema_value, &mut tags);
    for tag in [
        "related_add",
        "related_remove",
        "supersedes_add",
        "supersedes_remove",
    ] {
        assert!(
            tags.iter().any(|existing| existing == tag),
            "{tag} must be an extractable discriminator of the edit union"
        );
    }
    for retired in ["comment_add", "comment_update"] {
        assert!(
            !tags.iter().any(|existing| existing == retired),
            "{retired} retired from the edit union"
        );
    }
    // The comment writes are reachable through the `comments` tool's op
    // enum (served as the referenced `CommentOp` union).
    let comments_tool = tools.iter().find(|tool| tool.name == "comments").unwrap();
    let comments_schema =
        serde_json::to_value(&comments_tool.input_schema).expect("schema serializes");
    let comment_ops: Vec<String> = comments_schema["$defs"]["CommentOp"]["oneOf"]
        .as_array()
        .expect("the op union is served")
        .iter()
        .filter_map(|arm| arm["const"].as_str().map(str::to_string))
        .collect();
    for op in ["list", "show", "add", "update"] {
        assert!(
            comment_ops.iter().any(|value| value == op),
            "`{op}` must be a comments op: {comment_ops:?}"
        );
    }
    // The list reads fold into `elements` —
    // the retired names are gone from the registry, and the fold
    // successor IS live.
    for read in [
        "doc_related_list",
        "issue_related_list",
        "doc_supersedes_list",
        "issue_supersedes_list",
        "doc_comment_list",
        "issue_comment_list",
        "issue_subtask_list",
    ] {
        assert!(!names.contains(read), "{read} folds into elements");
    }
    assert!(names.contains("elements"), "elements is the fold successor");
}

/// The three
/// folded mutation tools are gone from the registry AND from the
/// parity/gating tables; `ping` is deleted outright — and the folded
/// ops are REACHABLE through the `edit` union.
#[test]
fn line_family_tools_removed_ping_deleted_and_ops_reachable() {
    const FOLDED: &[&str] = &[
        "doc_line_insert",
        "doc_line_replace",
        "doc_line_remove",
        "ping",
    ];
    let tools = NaskServer::tool_router().list_all();
    let names: std::collections::BTreeSet<&str> =
        tools.iter().map(|tool| tool.name.as_ref()).collect();
    for name in FOLDED {
        assert!(
            !names.contains(name),
            "{name} must be gone from the MCP registry after the fold"
        );
    }
    for (_cli, tool) in PARITY {
        assert!(
            !FOLDED.contains(tool),
            "{tool} must be gone from the PARITY mapping after the fold"
        );
    }
    for (name, _) in nask_api::TOOL_ANNOTATIONS {
        assert!(
            !FOLDED.contains(name),
            "{name} must be gone from TOOL_ANNOTATIONS after the fold"
        );
    }
    // The 3 new op tags are reachable through the `edit` union.
    let edit_tool = tools.iter().find(|tool| tool.name == "edit").unwrap();
    let schema_value = serde_json::to_value(&edit_tool.input_schema).expect("schema serializes");
    let mut tags = Vec::new();
    collect_op_consts(&schema_value, &mut tags);
    for tag in ["line_insert", "line_replace", "line_remove"] {
        assert!(
            tags.iter().any(|existing| existing == tag),
            "{tag} must be an extractable discriminator of the edit union"
        );
    }
}

/// The six folded mutation
/// tools are gone from the registry AND from the parity/gating tables
/// — removed names asserted ABSENT (the parity floor update).
#[test]
fn link_family_tools_removed_from_surface() {
    const FOLDED: &[&str] = &[
        "doc_link_add",
        "doc_link_edit",
        "doc_link_remove",
        "doc_wikilink_add",
        "doc_wikilink_edit",
        "doc_wikilink_remove",
    ];
    let tools = NaskServer::tool_router().list_all();
    let names: std::collections::BTreeSet<&str> =
        tools.iter().map(|tool| tool.name.as_ref()).collect();
    for name in FOLDED {
        assert!(
            !names.contains(name),
            "{name} must be gone from the MCP registry after the fold"
        );
    }
    for (_cli, tool) in PARITY {
        assert!(
            !FOLDED.contains(tool),
            "{tool} must be gone from the PARITY mapping after the fold"
        );
    }
    for (name, _) in nask_api::TOOL_ANNOTATIONS {
        assert!(
            !FOLDED.contains(name),
            "{name} must be gone from TOOL_ANNOTATIONS after the fold"
        );
    }
}

/// Preservation checks: (a) a batch MIXING coordinate
/// splices with element ops is rejected loudly per op; (b) element-op
/// staleness keeps the rejection shape with BOTH version
/// tokens; (c) every fold route carries its typed `op` const in the
/// `edit` inputSchema oneOf (the discriminator convention).
#[tokio::test]
async fn edit_element_batches_preserve_routing_and_rejection_shapes() -> anyhow::Result<()> {
    let root = temp_vault("element-batch-shapes");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Element shapes", "# Body\n").await?;
    let fresh = read_version(&client, &id).await?;

    // (a) mixed batch: splice + element -> whole-batch rejection.
    let mixed = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": id,
                "expect_version": fresh,
                "operations": [
                    {"kind": "update", "range": [9, 9], "text": "x"},
                    {"op": "frontmatter_set", "field": "k", "value": "v"}
                ]
            }))),
        )
        .await?;
    assert!(mixed.is_error.unwrap_or(false), "mixed batch must fail");
    let mixed_shape: serde_json::Value =
        serde_json::from_str(&first_text(&mixed)).expect("structured rejection JSON");
    assert_eq!(mixed_shape["applied"], false);
    assert_eq!(mixed_shape["ops"].as_array().map(Vec::len), Some(2));
    for verdict in mixed_shape["ops"].as_array().expect("verdicts") {
        assert_eq!(verdict["ok"], false);
        assert!(
            verdict["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("mix"),
            "{verdict}"
        );
    }

    // (b) stale element batch keeps token-bearing reasons.
    let stale = call_edit_elements(
        &client,
        &id,
        "sha256:stale",
        json!([{"op": "frontmatter_set", "field": "k", "value": "v"}]),
        false,
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false));
    let stale_shape: serde_json::Value =
        serde_json::from_str(&first_text(&stale)).expect("structured rejection JSON");
    let reason = stale_shape["ops"][0]["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("you sent sha256:stale") && reason.contains("current is"),
        "caller+current tokens preserved: {reason}"
    );

    // (c) inputSchema carries the oneOf/const op discriminators.
    let tools = client.list_all_tools().await?;
    let edit_schema = &tools
        .iter()
        .find(|tool| tool.name == "edit")
        .expect("edit tool present")
        .input_schema;
    let schema_value = serde_json::to_value(edit_schema).expect("schema serializes");
    let mut tags = Vec::new();
    collect_op_consts(&schema_value, &mut tags);
    for expected in [
        "frontmatter_set",
        "frontmatter_set_json",
        "frontmatter_remove",
        "category_set",
    ] {
        assert!(
            tags.iter().any(|tag| tag == expected),
            "missing {expected} const discriminator in edit inputSchema; found {tags:?}"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// The `edit` tool's `operations` inputSchema must
/// advertise the ARRAY shape the server deserializes. Commit 1811a0998
/// replaced `{"type":"array","items":...}` with a bare single-op `anyOf`,
/// so the model-facing contract was unusable (a schema-faithful agent sent
/// a lone object — rejected with `invalid type: map, expected a sequence` —
/// or emitted a JSON-encoded string). Pins the restored wrapper on the
/// REAL registry plus the tool count invariant.
#[test]
fn edit_operations_schema_advertises_the_array_shape() {
    let tools = NaskServer::tool_router().list_all();
    assert_eq!(tools.len(), 23, "the 23-tool registry invariant");
    let edit = tools
        .iter()
        .find(|tool| tool.name == "edit")
        .expect("edit tool present");
    let schema = serde_json::to_value(&edit.input_schema).expect("schema serializes");
    let operations = &schema["properties"]["operations"];
    assert_eq!(
        operations["type"], "array",
        "the operations property must advertise an array: {operations}"
    );
    assert!(
        operations.get("items").is_some(),
        "the operations array must carry items (the op union): {operations}"
    );
    assert!(
        schema["$defs"].get("EditOpArg").is_some(),
        "the EditOpArg union definition must stay reachable from the schema: {}",
        schema["$defs"]
    );
}

/// Secondary defense (server-side input hardening): a
/// JSON-encoded STRING of an operations array — the shape agent clients
/// emitted while the schema regression was live — is decoded and applied.
/// A proper array keeps working, a lone object keeps the sequence-oriented
/// rejection, and a malformed string fails loudly naming the decode error.
#[tokio::test]
async fn edit_decodes_string_encoded_operations_and_keeps_sequence_rejections() -> anyhow::Result<()>
{
    let root = temp_vault("edit-operations-tolerance");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let id = create_doc_via_mcp(&client, "doc", "Ops tolerance", "# Body\n").await?;

    // (a) proper array — the primary contract.
    let version = read_version(&client, &id).await?;
    let proper = bounded_call(
        "edit proper array",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": id,
            "expect_version": version,
            "operations": [{"op": "frontmatter_set", "field": "tier", "value": "gold"}]
        }))),
    )
    .await?;
    assert!(!proper.is_error.unwrap_or(false), "{}", first_text(&proper));

    // (b) string-encoded array (the flattened client shape) decodes and writes.
    let version = read_version(&client, &id).await?;
    let encoded =
        json!([{"op": "frontmatter_set", "field": "stage", "value": "silver"}]).to_string();
    let stringy = bounded_call(
        "edit string-encoded array",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": id,
            "expect_version": version,
            "operations": encoded
        }))),
    )
    .await?;
    assert!(
        !stringy.is_error.unwrap_or(false),
        "{}",
        first_text(&stringy)
    );
    let text = fs::read_to_string(doc_path(&root, "ops-tolerance"))?;
    assert!(
        text.contains("tier: \"gold\""),
        "the proper-array write landed: {text}"
    );
    assert!(
        text.contains("stage: \"silver\""),
        "the encoded-array write landed: {text}"
    );

    // (c) a lone object keeps the sequence-oriented rejection.
    let version = read_version(&client, &id).await?;
    let lone = bounded_call(
        "edit lone object",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": id,
            "expect_version": version,
            "operations": {"op": "frontmatter_set", "field": "nope", "value": "x"}
        }))),
    )
    .await?;
    assert!(
        lone.is_error.unwrap_or(false),
        "a lone object must be rejected"
    );
    assert!(
        first_text(&lone).contains("invalid type: map, expected a sequence"),
        "the rejection stays sequence-oriented: {}",
        first_text(&lone)
    );

    // (d) a malformed encoded string names the decode failure.
    let malformed = bounded_call(
        "edit malformed string",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": id,
            "expect_version": version,
            "operations": "not json"
        }))),
    )
    .await?;
    assert!(
        malformed.is_error.unwrap_or(false),
        "a malformed encoded string must be rejected"
    );
    let malformed_text = first_text(&malformed);
    assert!(
        malformed_text.contains("deserialize") && malformed_text.contains("does not decode"),
        "the decode failure must be named: {malformed_text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Recursively collect sibling const strings under property key `op`
/// (the discriminator extraction shared by this test's shape check).
fn collect_op_consts(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(tag) = map
                .get("op")
                .and_then(|op| op.get("const"))
                .and_then(serde_json::Value::as_str)
            {
                out.push(tag.to_string());
            }
            for child in map.values() {
                collect_op_consts(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_op_consts(item, out);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// The `resource_get(uri)` tool — ONE generic resource-lookup
// tool (the 14th tool of the amended end-state) for resources
// invisible to many clients. It delegates to the SAME read
// arms as `resources/read` (single-sourced in nask-core
// `resources::read_resource_uri`), so one URI serves byte-identical
// content through every channel.
// ---------------------------------------------------------------------------

/// Every served URI family is reachable through the tool, byte-identical
/// to what `resources/read` serves (the delegation contract).
#[tokio::test]
async fn resource_get_reads_every_resource_kind_byte_identical_to_resources_read()
-> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("resource-get"), "TEST")?).await;

    for uri in [
        "nask://guide",
        "nask://reference/op",
        "nask://reference/query-dsl",
        "nask://reference/doc-types",
        "nask://schema",
        "nask://template/docs/adr",
        "nask://template/issues/epic",
    ] {
        // The tool read.
        let result = client
            .call_tool(
                CallToolRequestParams::new("resource_get")
                    .with_arguments(args(&json!({ "uri": uri }))),
            )
            .await?;
        assert!(
            !result.is_error.unwrap_or(false),
            "{uri}: {}",
            first_text(&result)
        );
        let structured = result
            .structured_content
            .unwrap_or_else(|| panic!("{uri}: resource_get must return structuredContent"));
        assert_eq!(structured["uri"], uri, "the result echoes the fetched URI");

        // The resources/read of the same URI — the byte-identical oracle.
        let read = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await?;
        let read_text = match &read.contents[0] {
            ResourceContents::TextResourceContents { text, .. } => text.clone(),
            other => panic!("{uri}: expected text resource, got {other:?}"),
        };
        assert_eq!(
            structured["content"].as_str().expect("content string"),
            read_text,
            "{uri}: tool content must be byte-identical to resources/read"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// Unknown URIs and unknown template names fail LOUDLY as tool-level
/// errors (isError + actionable message naming the valid URI families) —
/// the agent's read channel must never fail silently.
#[tokio::test]
async fn resource_get_unknown_uri_is_loud_naming_valid_uris() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("resource-get-loud"), "TEST")?).await;

    for uri in [
        "nask://nope",
        "nask://template/nope",
        "nask://template/",
        "nask://template/foo/nope",
        "nask://template/docs/",
        "nask://template/issues/",
        "nask://template/docs/nope",
        "nask://template/issues/nope",
    ] {
        let result = client
            .call_tool(
                CallToolRequestParams::new("resource_get")
                    .with_arguments(args(&json!({ "uri": uri }))),
            )
            .await?;
        assert!(result.is_error.unwrap_or(false), "{uri} must be isError");
        let message = first_text(&result);
        assert!(
            !message.trim().is_empty(),
            "{uri}: the error message must be loud, not empty"
        );
    }
    // The unknown-family and retired-form errors name the valid URIs
    // (the actionable part), including both side-scoped families.
    for uri in ["nask://nope", "nask://template/nope", "nask://template/"] {
        let result = client
            .call_tool(
                CallToolRequestParams::new("resource_get")
                    .with_arguments(args(&json!({ "uri": uri }))),
            )
            .await?;
        let message = first_text(&result);
        for valid in [
            "nask://guide",
            "nask://schema",
            "nask://template/docs/{name}",
            "nask://template/issues/{name}",
        ] {
            assert!(
                message.contains(valid),
                "{uri}: unknown-URI error must name valid URIs; missing {valid}: {message}"
            );
        }
    }
    // Unknown names on a valid side name that side's valid set; empty
    // side names report the empty-name error.
    let unknown_docs = client
        .call_tool(
            CallToolRequestParams::new("resource_get")
                .with_arguments(args(&json!({ "uri": "nask://template/docs/nope" }))),
        )
        .await?;
    let message = first_text(&unknown_docs);
    assert!(
        message.contains("unknown docs template: nope; valid docs templates:"),
        "{message}"
    );
    let unknown_issues = client
        .call_tool(
            CallToolRequestParams::new("resource_get")
                .with_arguments(args(&json!({ "uri": "nask://template/issues/nope" }))),
        )
        .await?;
    let message = first_text(&unknown_issues);
    assert!(
        message.contains("unknown issues template: nope; valid issues templates:"),
        "{message}"
    );
    for uri in ["nask://template/docs/", "nask://template/issues/"] {
        let empty = client
            .call_tool(
                CallToolRequestParams::new("resource_get")
                    .with_arguments(args(&json!({ "uri": uri }))),
            )
            .await?;
        let message = first_text(&empty);
        assert!(message.contains("empty template name"), "{uri}: {message}");
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// Structured resource content on the TOOL path carries the same
/// ttlMs/cacheScope values as the resource methods — static
/// (300,000 ms / public), vault-derived (60,000 ms / private) — gated
/// on the negotiated protocol version exactly like the resource methods
/// (fields stay `null` below 2026-07-28, never 0).
#[tokio::test]
async fn resource_get_ttl_fields_gate_on_protocol_version() -> anyhow::Result<()> {
    // 2026-07-28 negotiation: hints present, values per the caching table.
    // rmcp 3.2.0 refuses to negotiate 2026-07-28 over `initialize`, so the
    // pair is wired directly at that version (`spawn_server_2026`).
    let vault = Vault::init(&temp_vault("resource-get-ttl"), "TEST")?;
    let (server_handle, client_2026) = spawn_server_2026(vault);

    let read_static = client_2026
        .call_tool(
            CallToolRequestParams::new("resource_get")
                .with_arguments(args(&json!({ "uri": "nask://guide" }))),
        )
        .await?;
    assert!(!read_static.is_error.unwrap_or(false));
    let structured = read_static.structured_content.expect("structured");
    assert_eq!(structured["ttl_ms"], 300_000, "{:?}", structured["ttl_ms"]);
    assert_eq!(structured["cache_scope"], "public");

    for uri in ["nask://schema", "nask://template/docs/adr"] {
        let result = client_2026
            .call_tool(
                CallToolRequestParams::new("resource_get")
                    .with_arguments(args(&json!({ "uri": uri }))),
            )
            .await?;
        assert!(!result.is_error.unwrap_or(false), "{uri}");
        let structured = result.structured_content.expect("structured");
        assert_eq!(structured["ttl_ms"], 60_000, "{uri}");
        assert_eq!(structured["cache_scope"], "private", "{uri}");
    }

    drop(client_2026.cancel().await);
    let _ = server_handle.await;
    let _ = std::fs::remove_dir_all(nask_core::test_support::scratch_path(
        "nask-mcp-resource-get-ttl",
    ));

    // Pre-2026-07-28 negotiation (the spawn_server default client):
    // the hint fields stay null — the same gate the resource methods
    // apply, never a 0 placeholder.
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("resource-get-ttl-old"), "TEST")?).await;
    let result = client
        .call_tool(
            CallToolRequestParams::new("resource_get")
                .with_arguments(args(&json!({ "uri": "nask://guide" }))),
        )
        .await?;
    let structured = result.structured_content.expect("structured");
    assert!(
        structured
            .get("ttl_ms")
            .is_none_or(serde_json::Value::is_null),
        "ttl_ms must be absent/null below 2026-07-28: {:?}",
        structured["ttl_ms"]
    );
    assert!(
        structured
            .get("cache_scope")
            .is_none_or(serde_json::Value::is_null),
        "cache_scope must be absent/null below 2026-07-28: {:?}",
        structured["cache_scope"]
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// Dynamic exposure: capability-gated
/// SUPPRESSION is legal only on session transports, and on a stateless
/// HTTP path the tool MUST stay always-on with a per-connection
/// invariant tools/list (SEP-2567). Nask ships NO suppression: the tool
/// is always present regardless of the client's negotiated
/// capabilities/protocol version — the invariance this test pins on the
/// live transports (the stateless-HTTP posture holds by construction:
/// nothing in the list path varies by client caps).
#[tokio::test]
async fn resource_get_is_always_listed_regardless_of_client_capabilities() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("resource-get-invariant"), "TEST")?;
    // rmcp 3.2.0 refuses to negotiate 2026-07-28 over `initialize`, so the
    // pair is wired directly at that version (`spawn_server_2026`).
    let (server_handle, client_2026) = spawn_server_2026(vault);

    for (label, client) in [("2026-07-28", &client_2026)] {
        let tools = client.list_all_tools().await?;
        let resource_get = tools
            .iter()
            .find(|tool| tool.name == "resource_get")
            .unwrap_or_else(|| {
                panic!(
                    "resource_get must be listed for a {label} client: {:?}",
                    tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>()
                )
            });
        // The description points at the index page — the tool is the
        // discoverability surface for weak-resource clients, and the
        // index (nask://guide) enumerates the served URI families; the
        // detail lives on the page, the description carries the pointer.
        let description = resource_get
            .description
            .as_deref()
            .expect("resource_get carries a description");
        assert!(
            description.contains("nask://guide"),
            "the description carries the index pointer: {description}"
        );
    }

    // The pointer target itself enumerates the families — the relocation
    // is checked, not assumed.
    let index = client_2026
        .read_resource(ReadResourceRequestParams::new("nask://guide"))
        .await?;
    let index_text = index
        .contents
        .iter()
        .find_map(|content| match content {
            ResourceContents::TextResourceContents { text, .. } => Some(text.clone()),
            _ => None,
        })
        .expect("the index serves text");
    for uri in [
        "nask://schema",
        "nask://template/docs/{name}",
        "nask://template/issues/{name}",
        "nask://reference/op",
    ] {
        assert!(
            index_text.contains(uri),
            "the index page must enumerate {uri}: {index_text}"
        );
    }

    drop(client_2026.cancel().await);
    let _ = server_handle.await;
    let _ = std::fs::remove_dir_all(nask_core::test_support::scratch_path(
        "nask-mcp-resource-get-invariant",
    ));

    // The default (2025-11-25) negotiation sees the tool too.
    let (server_handle, client) = spawn_server(Vault::init(
        &temp_vault("resource-get-invariant-old"),
        "TEST",
    )?)
    .await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        names.contains(&"resource_get"),
        "resource_get must be listed for a default-negotiation client: {names:?}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The suppression machinery (the `tools:` gate — the same
/// `ToolGatingConfig` `enable`/`disable_route` config) still governs the tool
/// on the session transport: an explicit deny removes it from the list
/// and rejects calls, exactly like every other non-always-on tool.
#[tokio::test]
async fn resource_get_gates_via_tools_config() -> anyhow::Result<()> {
    let root = temp_vault("resource-get-gating");
    let vault = Vault::init(&root, "TEST")?;
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(
        &nask_yaml,
        format!("{existing}tools:\n  deny: [resource_get]\n"),
    )?;

    let (server_handle, client) = spawn_server(vault).await;
    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        !names.contains(&"resource_get"),
        "a denied resource_get must be suppressed: {names:?}"
    );
    let result = client
        .call_tool(
            CallToolRequestParams::new("resource_get")
                .with_arguments(args(&json!({ "uri": "nask://guide" }))),
        )
        .await;
    assert!(
        result.is_err() || result.is_ok_and(|r| r.is_error.unwrap_or(false)),
        "a denied resource_get call must be rejected"
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// One wire contract for the edit family.
//
// A1 — per-op deserialize diagnostics (op index + op name + field);
// A2 — ONE envelope {applied, error, ops?, version?} for every tool-level
// failure of the edit/list/read/search family; A3 — text omitted by
// default with include_text opt-in.
// ---------------------------------------------------------------------------

/// The dense-batch bisect tax dies: one bad op in an 11-op element batch
/// is named by index, op name, offending field, expected field, and the
/// shape reference — the whole batch still gets its verdict table.
#[tokio::test]
async fn edit_tool_names_the_bad_op_in_a_dense_batch() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("dense-batch-diag"), "TEST")?).await;
    let doc_id = create_doc(&client, "doc", "Dense", "# Dense\n\ncontent\n").await?;

    let version = read_version(&client, &doc_id).await?;
    let mut ops: Vec<serde_json::Value> = (0..11)
        .filter(|index| *index != 7)
        .map(|index| json!({"op": "frontmatter_set", "field": format!("f{index}"), "value": "v"}))
        .collect();
    // The fresh-eyes pain, verbatim: `item_add` takes `item`, not `text`.
    ops.insert(7, json!({"op": "item_add", "text": "oops"}));

    let rejected = bounded_call(
        "edit_tool_names_the_bad_op_in_a_dense_batch/edit",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": doc_id,
            "expect_version": version,
            "operations": ops
        }))),
    )
    .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "the bad op must reject the batch"
    );
    let envelope: serde_json::Value = serde_json::from_str(first_text(&rejected).trim())
        .expect("error text is the envelope JSON");
    assert_eq!(envelope["applied"], json!(false));
    let verdicts = envelope["ops"].as_array().expect("verdict table");
    assert_eq!(verdicts.len(), 11, "one verdict per input op");
    for (index, verdict) in verdicts.iter().enumerate() {
        assert_eq!(
            verdict["op"], index,
            "verdict order matches input: {verdict:?}"
        );
        if index == 7 {
            assert_eq!(verdict["ok"], json!(false));
            let reason = verdict["reason"].as_str().expect("reason");
            assert!(reason.contains("item_add"), "names the op: {reason}");
            assert!(
                reason.contains("unknown field `text`"),
                "names the offending field: {reason}"
            );
            assert!(reason.contains("path"), "names an expected field: {reason}");
            assert!(
                reason.contains("nask://reference/op"),
                "points at the shape reference: {reason}"
            );
        } else {
            assert_eq!(verdict["ok"], json!(true), "op {index} was usable");
        }
    }
    // The snapshot exists, so the envelope carries the version token.
    assert!(
        envelope["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:")),
        "the envelope carries the snapshot version: {envelope}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// ONE envelope for every tool-level failure of the edit/read/search
/// family — the three-shape chaos dies: a splice rejection, an element
/// rejection, a read failure, and a search failure all parse as the same
/// `{applied: false, error, ...}` JSON object.
#[tokio::test]
async fn edit_family_failures_emit_one_envelope() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("one-envelope"), "TEST")?).await;
    let doc_id = create_doc(
        &client,
        "doc",
        "Envelope",
        "# Envelope\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
    )
    .await?;
    let version = read_version(&client, &doc_id).await?;

    // (1) splice rejection: per-op verdicts inside ops.
    let splice = bounded_call(
        "edit_family_failures_emit_one_envelope/splice-rejection",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": doc_id, "expect_version": version,
            "operations": [{"kind": "delete", "range": [9999, 9999]}]
        }))),
    )
    .await?;
    assert!(splice.is_error.unwrap_or(false), "splice must fail");
    let splice_json: serde_json::Value =
        serde_json::from_str(first_text(&splice).trim()).expect("envelope JSON");
    assert_eq!(splice_json["applied"], json!(false));
    assert_eq!(
        splice_json["ops"].as_array().expect("verdicts").len(),
        1,
        "one verdict for the single splice"
    );

    // (2) element rejection: same envelope, verdicts inside ops.
    let element = bounded_call(
        "edit_family_failures_emit_one_envelope/element-rejection",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": doc_id, "expect_version": version,
            "operations": [{"op": "frontmatter_set", "field": "id", "value": "hijack"}]
        }))),
    )
    .await?;
    assert!(element.is_error.unwrap_or(false), "element must fail");
    let element_json: serde_json::Value =
        serde_json::from_str(first_text(&element).trim()).expect("envelope JSON");
    assert_eq!(element_json["applied"], json!(false));
    assert!(element_json["ops"].as_array().is_some());

    // (3) read failure (unmatched section view): same envelope, no ops.
    let read = bounded_call(
        "edit_family_failures_emit_one_envelope/read-failure",
        &client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({
            "target": doc_id, "view": "section", "section": ["NoSuchSection"]
        }))),
    )
    .await?;
    assert!(read.is_error.unwrap_or(false), "read must fail");
    let read_json: serde_json::Value =
        serde_json::from_str(first_text(&read).trim()).expect("envelope JSON");
    assert_eq!(read_json["applied"], json!(false));
    assert!(
        read_json["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "the envelope carries the human summary: {read_json}"
    );

    // (4) search failure (zero-size page): same envelope.
    let search = bounded_call(
        "edit_family_failures_emit_one_envelope/search-failure",
        &client,
        CallToolRequestParams::new("search").with_arguments(args(&json!({
            "query": "sum", "limit": 0
        }))),
    )
    .await?;
    assert!(search.is_error.unwrap_or(false), "search must fail");
    let search_json: serde_json::Value =
        serde_json::from_str(first_text(&search).trim()).expect("envelope JSON");
    assert_eq!(search_json["applied"], json!(false));

    teardown(server_handle, client).await;
    Ok(())
}

/// A3: the edit result omits the full document by default
/// (`text_omitted: true`); `include_text: true` restores it.
#[tokio::test]
async fn edit_tool_text_policy_omits_by_default_and_restores_on_opt_in() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("text-policy-wire"), "TEST")?).await;
    let doc_id = create_doc(
        &client,
        "doc",
        "Payload",
        "# Payload\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nold body\n\n## Related\n\nrel\n",
    )
    .await?;
    let read = bounded_call(
        "edit_tool_text_policy_omits_by_default_and_restores_on_opt_in/read",
        &client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({"target": doc_id}))),
    )
    .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("read").clone();
    let version = read_json["version"].as_str().expect("version").to_string();
    let line_no = usize::try_from(
        read_json["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .find(|line| line["text"] == "old body")
            .expect("old body line")["number"]
            .as_u64()
            .expect("line number"),
    )
    .expect("fits usize");

    let applied = bounded_call(
        "edit_tool_text_policy_omits_by_default_and_restores_on_opt_in/edit-default",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": doc_id, "expect_version": version,
            "operations": [{"kind": "update", "range": [line_no, line_no], "text": "new body"}]
        }))),
    )
    .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "{}",
        first_text(&applied)
    );
    let result = applied.structured_content.expect("edit result");
    assert_eq!(result["text_omitted"], json!(true), "{result}");
    assert!(
        result.get("text").is_none_or(serde_json::Value::is_null),
        "no full document rides the success payload: {result}"
    );
    assert_eq!(result["changed"], json!(true));
    assert!(
        result["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:"))
    );

    // Opt back in: include_text restores the full document.
    let version2 = read_version(&client, &doc_id).await?;
    let echoed = bounded_call(
        "edit_tool_text_policy_omits_by_default_and_restores_on_opt_in/edit-include-text",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": doc_id, "expect_version": version2, "include_text": true,
            "operations": [{"kind": "update", "range": [line_no, line_no], "text": "newest body"}]
        }))),
    )
    .await?;
    assert!(!echoed.is_error.unwrap_or(false), "{}", first_text(&echoed));
    let echoed_json = echoed.structured_content.expect("echoed result");
    assert!(
        echoed_json.get("text_omitted").is_none(),
        "false text_omitted is omitted: {echoed_json}"
    );
    let text = echoed_json["text"].as_str().expect("full document");
    assert!(text.contains("newest body"), "{text}");

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The ONE wire error envelope covers EVERY tool — the
// issue/doc mutation family stops emitting bare-text isError prose.
// An agent faces ONE error shape on the wire, not two split along a
// family boundary it cannot see.
// ---------------------------------------------------------------------------

/// The error text of a failing call parses as the ONE envelope shape
/// (`{applied: false, error, ...}` — never prose).
#[tokio::test]
async fn mutation_family_failures_emit_one_envelope() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("mutation-envelope"), "TEST")?).await;

    // (1) issue_create rejection: the fresh-eyes evidence, verbatim —
    // the tracker-owned `labels` field leak must ride the envelope.
    let labels = bounded_call(
        "mutation_family_failures_emit_one_envelope/issue_create",
        &client,
        CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
            "title": "Leaky", "fields": {"labels": ["burst"]}
        }))),
    )
    .await?;
    assert!(labels.is_error.unwrap_or(false), "labels must reject");
    let envelope: serde_json::Value = serde_json::from_str(first_text(&labels).trim())
        .expect("error text is the envelope JSON, not prose");
    assert_eq!(envelope["applied"], json!(false));
    assert!(
        envelope["error"]
            .as_str()
            .is_some_and(|e| e.contains("tracker-owned")),
        "{envelope}"
    );

    // (2) issue_update rejection: a stale caller version is rejected
    // through the same envelope.
    let ok = bounded_call(
        "mutation_family_failures_emit_one_envelope/issue_create-ok",
        &client,
        CallToolRequestParams::new("issue_create")
            .with_arguments(args(&json!({"title": "Versioned"}))),
    )
    .await?;
    assert!(!ok.is_error.unwrap_or(false), "{}", first_text(&ok));
    let ok_json = ok.structured_content.expect("issue");
    let id = ok_json["id"].as_str().expect("issue id").to_string();
    let stale = bounded_call(
        "mutation_family_failures_emit_one_envelope/issue_update",
        &client,
        CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
            "id": id, "expect_version": "sha256:stale", "priority":"PriorityUnassigned"
        }))),
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale update must fail");
    let envelope: serde_json::Value =
        serde_json::from_str(first_text(&stale).trim()).expect("error text is the envelope JSON");
    assert_eq!(envelope["applied"], json!(false));
    assert!(
        envelope["error"]
            .as_str()
            .is_some_and(|e| e.contains("you sent")),
        "{envelope}"
    );

    // (3) doc_create rejection: reserved field via the fields map.
    let reserved = bounded_call(
        "mutation_family_failures_emit_one_envelope/doc_create",
        &client,
        CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc", "title": "Reserved",
            "fields": {"updated": "hijacked"}
        }))),
    )
    .await?;
    assert!(
        reserved.is_error.unwrap_or(false),
        "reserved field must reject"
    );
    let envelope: serde_json::Value = serde_json::from_str(first_text(&reserved).trim())
        .expect("error text is the envelope JSON");
    assert_eq!(envelope["applied"], json!(false));

    // (4) doc_rename rejection: unsafe stem.
    let doc = bounded_call(
        "mutation_family_failures_emit_one_envelope/doc_create-ok",
        &client,
        CallToolRequestParams::new("doc_create")
            .with_arguments(args(&json!({"doc_type": "doc", "title": "Rename me"}))),
    )
    .await?;
    assert!(!doc.is_error.unwrap_or(false), "{}", first_text(&doc));
    let doc_json = doc.structured_content.expect("doc");
    let stem = doc_json["path"]
        .as_str()
        .expect("path")
        .rsplit('/')
        .next()
        .expect("file name");
    let bad_stem = bounded_call(
        "mutation_family_failures_emit_one_envelope/doc_rename",
        &client,
        CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
            "id": stem, "new_stem": "Unsafe Stem!", "expect_version": "sha256:whatever"
        }))),
    )
    .await?;
    assert!(bad_stem.is_error.unwrap_or(false), "unsafe stem must fail");
    let envelope: serde_json::Value = serde_json::from_str(first_text(&bad_stem).trim())
        .expect("error text is the envelope JSON");
    assert_eq!(envelope["applied"], json!(false));

    // (5) elements rejection: unknown target.
    let elements = bounded_call(
        "mutation_family_failures_emit_one_envelope/elements",
        &client,
        CallToolRequestParams::new("elements").with_arguments(args(&json!({
            "target": "NASK-zzzzzz", "view": "related"
        }))),
    )
    .await?;
    assert!(
        elements.is_error.unwrap_or(false),
        "unknown target must fail"
    );
    let envelope: serde_json::Value = serde_json::from_str(first_text(&elements).trim())
        .expect("error text is the envelope JSON");
    assert_eq!(envelope["applied"], json!(false));

    // (6) commits-view rejection: unknown issue.
    let links = bounded_call(
        "mutation_family_failures_emit_one_envelope/read-commits",
        &client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({
            "target": "NASK-zzzzzz",
            "view": "commits"
        }))),
    )
    .await?;
    assert!(links.is_error.unwrap_or(false), "unknown issue must fail");
    let envelope: serde_json::Value =
        serde_json::from_str(first_text(&links).trim()).expect("error text is the envelope JSON");
    assert_eq!(envelope["applied"], json!(false));

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The read payload for issues carries `status`.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn issue_read_payload_carries_status() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("read-status"), "TEST")?).await;
    let issue = bounded_call(
        "issue_read_payload_carries_status/create",
        &client,
        CallToolRequestParams::new("issue_create")
            .with_arguments(args(&json!({"title": "Status shown"}))),
    )
    .await?;
    assert!(!issue.is_error.unwrap_or(false), "{}", first_text(&issue));
    let issue_json = issue.structured_content.expect("issue");
    let id = issue_json["id"].as_str().expect("issue id").to_string();

    let read = bounded_call(
        "issue_read_payload_carries_status/read",
        &client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({"target": id}))),
    )
    .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("read payload");
    assert_eq!(
        read_json["status"].as_str(),
        Some("open"),
        "the issue's status rides the read payload: {read_json}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// End-to-end (wire): a doc_create with a rumdl-dirty body
// succeeds (no create-side gate); the line edit that FIXES the
// pre-existing findings succeeds (the splice-path deadlock is dead).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lint_dirty_create_then_fixing_edit_succeeds() -> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("dirty-e2e"), "TEST")?).await;

    // MD022-dirty body: no blank lines above headings. Create succeeds
    // (only SECTIONS conformance findings, if any, are reported).
    let created = bounded_call(
        "lint_dirty_create_then_fixing_edit_succeeds/create",
        &client,
        CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
            "doc_type": "doc", "title": "Dirty body",
            "body": "# Dirty body\n## Summary\nsummary\n## Context\nctx\n## Details\ndet\n## Related\nrel"
        }))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("doc");
    let stem = created_json["path"]
        .as_str()
        .expect("path")
        .rsplit('/')
        .next()
        .expect("file name");

    // Locate the `## Summary` line in full-document coordinates (the
    // body override sits under the injected frontmatter, so the line
    // number comes from the read, not from the request payload).
    let read = bounded_call(
        "lint_dirty_create_then_fixing_edit_succeeds/read",
        &client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({"target": stem}))),
    )
    .await?;
    assert!(!read.is_error.unwrap_or(false), "{}", first_text(&read));
    let read_json = read.structured_content.expect("read payload");
    let version = read_json["version"].as_str().expect("version").to_string();
    let summary_line = usize::try_from(
        read_json["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .find(|line| line["text"] == "## Summary")
            .expect("## Summary line")["number"]
            .as_u64()
            .expect("line number"),
    )
    .expect("fits usize");

    // The fixing edit: insert the blank line ABOVE `## Summary`
    // (zero-width cursor = insertion point before that line).
    // Pre-existing MD022 findings must not block the op that fixes one.
    let fixing = bounded_call(
        "lint_dirty_create_then_fixing_edit_succeeds/fixing-edit",
        &client,
        CallToolRequestParams::new("edit").with_arguments(args(&json!({
            "target": stem, "expect_version": version,
            "operations": [{"kind": "insert", "range": [summary_line, summary_line], "text": "\n"}]
        }))),
    )
    .await?;
    assert!(
        !fixing.is_error.unwrap_or(false),
        "the fixing edit must succeed on a pre-dirty doc: {}",
        first_text(&fixing)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[test]
fn issue_update_accepts_target_alias_for_the_issue_id() {
    // `issue_update` names the subject `id` while
    // read/edit/elements use `target` — the alias keeps the
    // cross-tool pattern-match working without loosening the wire.
    let aliased: nask_mcp::IssueUpdateArgs = serde_json::from_value(json!({
        "target": "NASK-aaaaaa",
        "expect_version": "deadbeef",
    }))
    .map_err(|error| error.to_string())
    .unwrap_or_else(|error| panic!("target alias must deserialize: {error}"));
    assert_eq!(aliased.id, "NASK-aaaaaa");

    let loosened = serde_json::from_value::<nask_mcp::IssueUpdateArgs>(json!({
        "target": "NASK-aaaaaa",
        "expect_version": "deadbeef",
        "bogus": 1,
    }));
    assert!(
        loosened.is_err(),
        "the alias must not loosen deny_unknown_fields"
    );
}

#[tokio::test]
async fn issue_update_label_normalization_matches_birth_state() -> anyhow::Result<()> {
    // The update-side label loop must run the same
    // normalization as birth-state create (trim + reject-empty +
    // dedupe) — the wrote-verbatim asymmetry made "  ci  " unreachable
    // via `tags:<label>` search and stored "" silently.
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("update-label-normalize"), "TEST")?).await;

    let created = bounded_call(
        "issue_update_label_normalization/create",
        &client,
        CallToolRequestParams::new("issue_create")
            .with_arguments(args(&json!({"title": "Update label normalize"}))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let version = mcp_issue_version(&client, &id).await;

    // A whitespace-only label is a loud rejection naming the rule.
    let empty = bounded_call(
        "issue_update_label_normalization/empty-label",
        &client,
        CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
            "id": id, "expect_version": version, "label": ["  "]
        }))),
    )
    .await?;
    assert!(
        empty.is_error.unwrap_or(false),
        "whitespace-only label must be rejected: {}",
        first_text(&empty)
    );
    assert!(
        first_text(&empty).contains("label must not be empty"),
        "rejection names the rule: {}",
        first_text(&empty)
    );

    // Untrimmed labels store trimmed; duplicates collapse.
    let trimmed = bounded_call(
        "issue_update_label_normalization/trim-dedupe",
        &client,
        CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
            "id": id,
            "expect_version": mcp_issue_version(&client, &id).await,
            "label": ["  ci  ", "ci"]
        }))),
    )
    .await?;
    assert!(
        !trimmed.is_error.unwrap_or(false),
        "{}",
        first_text(&trimmed)
    );

    // The stored (normalized) label is member-matchable via tags: search.
    let search = bounded_call(
        "issue_update_label_normalization/tags-search",
        &client,
        CallToolRequestParams::new("search").with_arguments(args(
            &json!({"query": "tags:ci", "scope": "issues", "limit": 10}),
        )),
    )
    .await?;
    let text = first_text(&search);
    assert!(
        text.contains(&id),
        "the normalized update label must be tags:-searchable: {text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn search_open_error_rides_the_refresh_shaped_mapper() -> anyhow::Result<()> {
    // The residual cross-process window — the search path's
    // Index::open (after refresh) can fail with raw tantivy noise while
    // another nask process is inside its remove-dir→create rebuild —
    // must ride the same refresh-shaped mapper, never raw engine noise
    // ("search must work" contract + retry/reindex guidance).
    let root = temp_vault("search-open-error-mapped");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    // Prime: one content-bearing doc, then a search that builds the
    // index snapshot (auto-index on; needs_rebuild稳定 false after).
    let created = bounded_call(
        "search_open_error_mapped/prime-create",
        &client,
        CallToolRequestParams::new("issue_create")
            .with_arguments(args(&json!({"title": "Open error mapped"}))),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let build = bounded_call(
        "search_open_error_mapped/prime-search",
        &client,
        CallToolRequestParams::new("search")
            .with_arguments(args(&json!({"query": "", "scope": "all", "limit": 10}))),
    )
    .await?;
    assert!(!build.is_error.unwrap_or(false), "{}", first_text(&build));

    // Deterministic open-site failure without moving the source
    // fingerprint: garbage meta.json (needs_rebuild stays false → the
    // refresh skips → Index::open hits the corrupt directory).
    let index_dir = root.join(".nask/index");
    fs::write(index_dir.join("meta.json"), b"garbage not json")?;

    let corrupted = bounded_call(
        "search_open_error_mapped/corrupt-open",
        &client,
        CallToolRequestParams::new("search")
            .with_arguments(args(&json!({"query": "", "scope": "all", "limit": 10}))),
    )
    .await?;
    assert!(
        corrupted.is_error.unwrap_or(false),
        "the open failure must surface as a tool error: {}",
        first_text(&corrupted)
    );
    let text = first_text(&corrupted);
    assert!(
        text.contains("search must work — index refresh failed: "),
        "the open-site error must ride the shared mapper (actionable \
         'search must work' prefix + retry/doctor guidance; the raw \
         chain stays in-text inside the mapped message), got: {text}"
    );
    assert!(
        text.contains("(retry, or run nask vault index rebuild to rebuild the index)"),
        "the mapped message carries the repair path: {text}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn doc_create_category_param_feeds_the_mandatory_field() -> anyhow::Result<()> {
    let root = temp_vault("cat-param");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // The dedicated category parameter must populate the
    // mandatory category field — no `fields` workaround needed.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Category param probe",
                "category": "tooling",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "category param create must succeed: {}",
        first_text(&created)
    );
    let summary = created.structured_content.expect("structured summary");
    let doc_path = summary["path"].as_str().expect("path field");
    let file = fs::read_to_string(root.join(doc_path))?;
    assert!(
        file.contains("category: \"tooling\""),
        "the category param must feed the category field: {file}"
    );

    // The fields-map path still works and still wins when both are set.
    let both = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Both routes probe",
                "category": "one",
                "fields": {"category": "two"},
            }))),
        )
        .await?;
    assert!(!both.is_error.unwrap_or(false), "{}", first_text(&both));

    // Invalid category values keep the loud validation.
    let bad = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "research-note",
                "title": "Bad category probe",
                "category": "a b",
            }))),
        )
        .await?;
    assert!(
        bad.is_error.unwrap_or(false),
        "an unsafe category must be rejected: {}",
        first_text(&bad)
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn read_integrity_view_classifies_the_target_links() -> anyhow::Result<()> {
    // The read tool's integrity view — the document-level
    // link-integrity report over the MCP face, byte-compatible with the
    // CLI's `read --mode integrity --json` payload.
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("read-integrity"), "TEST")?).await;

    let create = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Integrity target",
                "body": "self [[integrity-target]] and [[no-such]] and [ok](./integrity-target.md).\n",
            }))),
        )
        .await?;
    assert!(!create.is_error.unwrap_or(false), "{}", first_text(&create));
    let created = create.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    let out = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": created,
                "view": "integrity",
            }))),
        )
        .await?;
    assert!(!out.is_error.unwrap_or(false), "{}", first_text(&out));
    let payload = out.structured_content.expect("integrity payload");
    let entries = payload["entries"].as_array().expect("entries");
    assert_eq!(payload["view"], "integrity", "{payload}");
    assert_eq!(payload["summary"]["total"], 3, "{payload}");
    assert_eq!(payload["summary"]["resolved"], 0, "{payload}");
    // Both self-links resolve to the target itself: the doc body's
    // [[integrity-target]] (by stem) and the canonical relative
    // [ok](./integrity-target.md) path.
    assert_eq!(payload["summary"]["self_links"], 2, "{payload}");
    assert_eq!(payload["summary"]["unresolved"], 1, "{payload}");
    assert_eq!(entries.len(), 3);
    assert!(payload["version"].as_str().unwrap().starts_with("sha256:"));
    let self_entry = entries
        .iter()
        .find(|entry| entry["status"] == "self")
        .expect("self entry");
    assert_eq!(self_entry["kind"], "wikilink");
    assert!(self_entry["line"].is_u64());
    assert!(self_entry["column"].is_u64());

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn read_neighbors_and_path_views_traverse_the_graph() -> anyhow::Result<()> {
    // The typed N-hop neighborhood + the shortest typed path
    // over the read tool, 1:1 with the CLI's traversal modes.
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("read-traversal"), "TEST")?).await;

    for title in ["Root Doc", "Middle Doc", "Leaf Doc", "Island"] {
        let body = match title {
            "Root Doc" => "[[middle-doc]]\n",
            "Middle Doc" => "[[middle-doc|alias]] and [leaf](docs/leaf-doc.md)\n",
            "Leaf Doc" => "leaf body\n",
            "Island" => "island body\n",
            _ => "",
        };
        let call = client
            .call_tool(
                CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                    "doc_type": "doc",
                    "title": title,
                    "body": body,
                }))),
            )
            .await?;
        assert!(
            !call.is_error.unwrap_or(false),
            "{}: {}",
            title,
            first_text(&call)
        );
    }

    // The neighborhood of root-doc: middle-doc at depth 1, leaf-doc at 2.
    let out = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "root-doc",
                "view": "neighbors",
                "depth": 2,
                "direction": "out",
            }))),
        )
        .await?;
    assert!(!out.is_error.unwrap_or(false), "{}", first_text(&out));
    let payload = out.structured_content.expect("neighbors payload");
    assert_eq!(payload["view"], "neighbors", "{payload}");
    assert_eq!(payload["depth"], 2);
    assert_eq!(payload["direction"], "out");
    assert_eq!(payload["edge"], "all");
    assert_eq!(payload["node"]["kind"], "doc");
    let hits = payload["neighbors"].as_array().expect("hits");
    let middle = hits
        .iter()
        .find(|hit| hit["node"]["path"] == "docs/knowledge/middle-doc.md")
        .expect("middle-doc in the neighborhood");
    assert_eq!(middle["depth"], 1);
    let leaf = hits
        .iter()
        .find(|hit| hit["node"]["path"] == "docs/knowledge/leaf-doc.md")
        .expect("leaf-doc at depth 2");
    assert_eq!(leaf["depth"], 2, "two hops");
    // The island never joins.
    assert!(!payload.to_string().contains("island"));

    // The shortest path root-doc -> island is the loud no-path result.
    let out = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "root-doc",
                "view": "path",
                "to": "island",
            }))),
        )
        .await?;
    assert!(!out.is_error.unwrap_or(false), "{}", first_text(&out));
    let payload = out.structured_content.expect("path payload");
    assert_eq!(payload["view"], "path");
    assert_eq!(payload["found"], false);
    assert!(payload["note"].is_string(), "{payload}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn read_file_unchanged_stub_serves_repeat_reads_only() -> anyhow::Result<()> {
    // The long-lived MCP session is where the read cache
    // pays — a repeated read of an unchanged body (same content hash,
    // covered span) returns the typed `file_unchanged` stub; a version
    // bump re-emits; instruction docs never stub.
    let vault = Vault::init(&temp_vault("read-cache"), "TEST")?;
    fs::write(vault.root.join("AGENTS.md"), "# Instructions\n").ok();
    let (server_handle, client) = spawn_server(vault).await;

    let create = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Cache target",
                "body": "## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\nline one\nline two\nline three\n\n## Related\n\n- [[cache-target]]\n",
            }))),
        )
        .await?;
    assert!(!create.is_error.unwrap_or(false), "{}", first_text(&create));
    let created = create.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // First read: the full numbered payload.
    let first = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": created,
                "view": "full",
            }))),
        )
        .await?;
    assert!(!first.is_error.unwrap_or(false), "{}", first_text(&first));
    let first_payload = first.structured_content.expect("first full");
    assert_eq!(first_payload["view"], "full");
    let version = first_payload["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(
        first_payload["lines"].as_array().expect("lines").len(),
        0,
        "the full read must return lines"
    );

    // Repeat read: the typed file_unchanged stub, unchanged:true with the
    // same version token.
    let second = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": created,
                "view": "full",
            }))),
        )
        .await?;
    assert!(!second.is_error.unwrap_or(false), "{}", first_text(&second));
    let stub = second.structured_content.expect("stub");
    assert_eq!(stub["view"], "file_unchanged", "{stub}");
    assert_eq!(stub["unchanged"], true);
    assert_eq!(stub["version"], version, "the stub carries the same hash");
    assert!(stub["previous_range"].is_array(), "{stub}");
    assert!(
        stub["path"]
            .as_str()
            .is_some_and(|path| path.contains("cache-target.md")),
        "the stub names the unchanged file: {stub}"
    );

    // A change bumps the version and re-emits the body (target a body
    // line that is not protected — managed frontmatter is never editable).
    let body_line = first_payload["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .find(|line| line["text"] == "line two" && !line["protected"].as_bool().unwrap_or(false))
        .unwrap_or_else(|| {
            let texts: Vec<_> = first_payload["lines"]
                .as_array()
                .expect("lines")
                .iter()
                .map(|line| format!("{} protected={:?}", line["text"], line["protected"]))
                .collect();
            panic!(
                "no editable 'line two' in the payload:\n{}",
                texts.join("\n")
            )
        })["number"]
        .as_u64()
        .expect("line number");
    let body_line: usize = body_line.try_into().expect("line number fits usize");
    let edit = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": created,
                "expect_version": version,
                "operations": [
                    {"kind": "update", "range": [body_line, body_line], "text": "line two edited"}
                ],
            }))),
        )
        .await?;
    assert!(!edit.is_error.unwrap_or(false), "{}", first_text(&edit));
    let changed = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": created,
                "view": "full",
            }))),
        )
        .await?;
    let changed_payload = changed.structured_content.expect("changed full");
    assert_eq!(changed_payload["view"], "full", "a changed body re-emits");
    assert_ne!(changed_payload["version"], version);

    // Instruction docs never serve the stub (freshness stays visible).
    let _ = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "./AGENTS.md",
                "view": "full",
            }))),
        )
        .await?;
    let again = client
        .call_tool(
            CallToolRequestParams::new("read").with_arguments(args(&json!({
                "target": "./AGENTS.md",
                "view": "full",
            }))),
        )
        .await?;
    assert!(!again.is_error.unwrap_or(false), "{}", first_text(&again));
    assert_eq!(
        again.structured_content.expect("instruction")["view"],
        "full",
        "AGENTS.md never stubs"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_accepts_current_token_from_a_non_read_surface() -> anyhow::Result<()> {
    // The MCP-edit-only session read gate is retired — the version token
    // is a freshness proof, not a session-read proof.
    // A current token served by a NON-read surface (here `elements`)
    // is accepted by `edit`; only a CAS-stale token rejects.
    let vault = Vault::init(&temp_vault("non-read-token-edit"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Non-read token",
                "body": "# Non-read token\n\n## Summary\n\nsum\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // No session `read` of this doc: the token comes from a listing.
    let listing = bounded_call(
        "elements",
        &client,
        CallToolRequestParams::new("elements").with_arguments(args(&json!({
            "target": doc_id,
            "view": "related",
        }))),
    )
    .await?;
    assert!(
        !listing.is_error.unwrap_or(false),
        "{}",
        first_text(&listing)
    );
    let version = listing.structured_content.expect("listing")["version"]
        .as_str()
        .expect("version")
        .to_string();

    // The current token applies without any session gate. Locate the
    // probe line from disk so the splice is robust to frontmatter shape.
    let before = fs::read_to_string(doc_path(&vault.root, "non-read-token"))?;
    let probe = before
        .lines()
        .position(|line| line == "sum")
        .expect("probe line")
        + 1;
    let edited = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": [{"kind": "update", "range": [probe, probe], "text": "accepted"}],
            }))),
        )
        .await?;
    assert!(
        !edited.is_error.unwrap_or(false),
        "a current token from a non-read surface must apply: {}",
        first_text(&edited)
    );
    let on_disk = fs::read_to_string(doc_path(&vault.root, "non-read-token"))?;
    assert!(on_disk.contains("accepted"), "{on_disk}");

    // The pre-edit token is now stale: the CAS rejects it loudly.
    let stale = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": [{"kind": "update", "range": [probe, probe], "text": "stale write"}],
            }))),
        )
        .await?;
    assert!(stale.is_error.unwrap_or(false), "a stale token must reject");
    assert!(
        first_text(&stale).contains("stale"),
        "{}",
        first_text(&stale)
    );
    let after = fs::read_to_string(doc_path(&vault.root, "non-read-token"))?;
    assert!(
        !after.contains("stale write"),
        "no write on the stale rejection"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_search_replace_op_replaces_unique_anchor() -> anyhow::Result<()> {
    // The `edit` tool's `search_replace` op is the prose
    // fast-follow on the MCP surface — unique anchor, exact-first then
    // tolerant, full verification report.
    let vault = Vault::init(&temp_vault("search-replace-mcp"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Prose",
                "body": "# Prose\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nunique prose line\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;

    let replaced = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": [{"op": "search_replace", "anchor": "unique prose line", "content": "replacement line"}],
            }))),
        )
        .await?;
    assert!(
        !replaced.is_error.unwrap_or(false),
        "{}",
        first_text(&replaced)
    );
    let json = replaced.structured_content.expect("result");
    assert_eq!(json["changed"], true);
    assert!(json.get("reparse_ok").is_none(), "{json}");
    assert!(json.get("new_lint_findings").is_none(), "{json}");
    assert!(json.get("text").is_none(), "{json}");
    assert_eq!(json["text_omitted"], true);
    let on_disk = fs::read_to_string(doc_path(&vault.root, "prose"))?;
    assert!(on_disk.contains("replacement line"), "{on_disk}");
    assert!(!on_disk.contains("unique prose line"), "{on_disk}");

    // An ambiguous anchor rejects loudly without a write: a second doc
    // with TWO identical anchor lines from creation.
    let ambiguous_doc = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Ambiguous",
                "body": "# Ambiguous\n\n## Summary\n\nsame text\n\n## Context\n\nsame text\n",
            }))),
        )
        .await?;
    let ambiguous_id = ambiguous_doc.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version_amb = read_version(&client, &ambiguous_id).await?;
    let ambiguous = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": ambiguous_id,
                "expect_version": version_amb,
                "operations": [{"op": "search_replace", "anchor": "same text", "content": "x"}],
            }))),
        )
        .await?;
    assert!(ambiguous.is_error.unwrap_or(false), "ambiguous must fail");
    assert!(
        first_text(&ambiguous).contains("ambiguous"),
        "{}",
        first_text(&ambiguous)
    );
    let amb_disk = fs::read_to_string(doc_path(&vault.root, "ambiguous"))?;
    assert!(
        !amb_disk.contains("\nx\n") && amb_disk.contains("same text"),
        "no write on ambiguity"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_anchor_only_op_applies_without_expect_version() -> anyhow::Result<()> {
    // The MCP opt-out — the
    // `search_replace` op's `anchor_only` field with NO `expect_version`;
    // the live unique anchor is the only freshness carrier.
    let vault = Vault::init(&temp_vault("anchor-only-mcp"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Opted",
                "body": "# Opted\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nopt line\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let replaced = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "operations": [{
                    "op": "search_replace",
                    "anchor": "opt line",
                    "content": "opted line",
                    "anchor_only": true,
                }],
            }))),
        )
        .await?;
    assert!(
        !replaced.is_error.unwrap_or(false),
        "anchor-only must apply with no token: {}",
        first_text(&replaced)
    );
    let json = replaced.structured_content.expect("result");
    assert_eq!(json["changed"], true);
    let on_disk = fs::read_to_string(doc_path(&vault.root, "opted"))?;
    assert!(on_disk.contains("opted line"), "{on_disk}");
    assert!(!on_disk.contains("opt line"), "{on_disk}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_anchor_only_op_still_enforces_a_supplied_expect_version() -> anyhow::Result<()> {
    // A supplied token on the opt-out path is still compared and
    // enforced — a stale one rejects with zero bytes written.
    let vault = Vault::init(&temp_vault("anchor-only-stale-mcp"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Opted Stale",
                "body": "# Opted Stale\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nkeep me\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let stale = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": "sha256:stale",
                "operations": [{
                    "op": "search_replace",
                    "anchor": "keep me",
                    "content": "must not land",
                    "anchor_only": true,
                }],
            }))),
        )
        .await?;
    assert!(
        stale.is_error.unwrap_or(false),
        "a stale supplied token rejects on the opt-out path"
    );
    assert!(
        first_text(&stale).contains("stale"),
        "{}",
        first_text(&stale)
    );
    let on_disk = fs::read_to_string(doc_path(&vault.root, "opted-stale"))?;
    assert!(
        !on_disk.contains("must not land"),
        "zero bytes on the stale rejection: {on_disk}"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_search_replace_default_still_requires_expect_version_on_the_wire()
-> anyhow::Result<()> {
    // Without `anchor_only` an
    // omitted `expect_version` is the typed `precondition_required`
    // envelope, never an apply.
    let vault = Vault::init(&temp_vault("anchor-only-default-mcp"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Default Gate",
                "body": "# Default Gate\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody line\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let omitted = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "operations": [{"op": "search_replace", "anchor": "body line", "content": "x"}],
            }))),
        )
        .await?;
    assert!(
        omitted.is_error.unwrap_or(false),
        "the default still requires the token"
    );
    let message = first_text(&omitted);
    assert!(
        message.contains("missing version token"),
        "the typed required class, not a transport error: {message}"
    );
    let on_disk = fs::read_to_string(doc_path(&vault.root, "default-gate"))?;
    assert!(!on_disk.contains("\nx\n"), "no write: {on_disk}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_anchor_only_op_miss_and_ambiguity_reject_on_the_wire() -> anyhow::Result<()> {
    // On the wire: a miss and an ambiguity are hard rejects with the
    // named recovery, zero bytes on both.
    let vault = Vault::init(&temp_vault("anchor-only-rejects-mcp"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Rejects",
                "body": "# Rejects\n\n## Summary\n\nsame text\n\n## Context\n\nsame text\n\n## Details\n\nunique bit\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ambiguous = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "operations": [{
                    "op": "search_replace",
                    "anchor": "same text",
                    "content": "x",
                    "anchor_only": true,
                }],
            }))),
        )
        .await?;
    assert!(ambiguous.is_error.unwrap_or(false), "ambiguity must reject");
    assert!(
        first_text(&ambiguous).contains("ambiguous"),
        "{}",
        first_text(&ambiguous)
    );

    let miss = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "operations": [{
                    "op": "search_replace",
                    "anchor": "no such prose anywhere",
                    "content": "x",
                    "anchor_only": true,
                }],
            }))),
        )
        .await?;
    assert!(miss.is_error.unwrap_or(false), "anchor miss must reject");
    let miss_text = first_text(&miss);
    assert!(
        miss_text.contains("closest") || miss_text.contains("suggest"),
        "the named recovery survives: {miss_text}"
    );

    let on_disk = fs::read_to_string(doc_path(&vault.root, "rejects"))?;
    assert!(on_disk.contains("same text"), "no write: {on_disk}");
    assert!(!on_disk.contains("\nx\n"), "no write: {on_disk}");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_dry_run_search_replace_leaves_bytes_unchanged() -> anyhow::Result<()> {
    // `search_replace` rejects `dry_run` loudly through the op-0
    // rejection envelope carrying the target's current version — both on
    // the token-bound default and the anchor-only opt-out — and writes
    // no bytes.
    let vault = Vault::init(&temp_vault("search-replace-dry"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Dry prose",
                "body": "# Dry prose\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ndo not write me\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&vault.root, "dry-prose");
    let before = fs::read_to_string(&path)?;

    for anchor_only in [false, true] {
        let mut request = json!({
            "target": doc_id,
            "dry_run": true,
            "operations": [{"op": "search_replace", "anchor": "do not write me", "content": "written"}],
        });
        if anchor_only {
            request["operations"][0]["anchor_only"] = json!(true);
        } else {
            request["expect_version"] = json!(version);
        }
        let rejected = client
            .call_tool(CallToolRequestParams::new("edit").with_arguments(args(&request)))
            .await?;
        assert!(
            rejected.is_error.unwrap_or(false),
            "dry_run + search_replace must reject loudly: {}",
            first_text(&rejected)
        );
        assert_eq!(
            rejected.content.len(),
            1,
            "one text content block carries the envelope: {:?}",
            rejected.content
        );
        assert!(
            rejected.structured_content.is_none(),
            "the rejection carries no structured content: {:?}",
            rejected.structured_content
        );
        let envelope: serde_json::Value = serde_json::from_str(&first_text(&rejected))?;
        assert_eq!(envelope["applied"], false, "{envelope}");
        assert_eq!(envelope["version"], json!(version), "{envelope}");
        assert_eq!(
            envelope["ops"],
            json!([{
                "op": 0,
                "kind": "Update",
                "ok": false,
                "reason": "dry_run is not supported for search_replace (the prose fast-follow applies through the single-op line seam)",
                "suggestion": "drop dry_run to apply the replacement, or use a coordinate splice or element op for a simulated edit"
            }]),
            "anchor_only={anchor_only}: {envelope}"
        );
        assert_eq!(
            fs::read_to_string(&path)?,
            before,
            "anchor_only={anchor_only}: no write on the dry-run rejection"
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_search_replace_missing_token_returns_op_zero_envelope() -> anyhow::Result<()> {
    // An omitted `expect_version` on the default `search_replace` class
    // runs the typed precondition rejection through the op-0 envelope
    // with the real current version.
    let vault = Vault::init(&temp_vault("search-replace-missing-token"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Missing Token",
                "body": "# Missing Token\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody line\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&vault.root, "missing-token");
    let before = fs::read_to_string(&path)?;

    let rejected = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "operations": [{"op": "search_replace", "anchor": "body line", "content": "x"}],
            }))),
        )
        .await?;
    assert!(
        rejected.is_error.unwrap_or(false),
        "the default requires a token: {}",
        first_text(&rejected)
    );
    assert!(
        rejected.structured_content.is_none(),
        "the rejection carries no structured content: {:?}",
        rejected.structured_content
    );
    let envelope: serde_json::Value = serde_json::from_str(&first_text(&rejected))?;
    assert_eq!(envelope["applied"], false, "{envelope}");
    assert_eq!(envelope["version"], json!(version), "{envelope}");
    let ops = envelope["ops"].as_array().expect("ops array");
    assert_eq!(ops.len(), 1, "{envelope}");
    assert_eq!(ops[0]["op"], 0, "{envelope}");
    assert_eq!(ops[0]["kind"], "Update", "{envelope}");
    assert_eq!(ops[0]["ok"], false, "{envelope}");
    assert!(
        ops[0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("missing version token")),
        "{envelope}"
    );
    assert!(ops[0]["suggestion"].is_string(), "{envelope}");
    assert_eq!(fs::read_to_string(&path)?, before, "no write");

    teardown(server_handle, client).await;
    Ok(())
}

fn assert_delegated_dry_run_payload(
    payload: &serde_json::Value,
    version: &str,
    tag: &str,
    message: &str,
    display_path: &str,
) {
    assert_eq!(payload["dry_run"], true, "{payload}");
    assert_eq!(payload["changed"], false, "{payload}");
    assert_eq!(payload["version"], json!(version), "{payload}");
    assert_eq!(payload["text_omitted"], true, "{payload}");
    assert!(payload.get("text").is_none(), "{payload}");
    assert!(
        payload.get("ops").is_none(),
        "no ops verdict is synthesised for a delegated op: {payload}"
    );
    assert_eq!(payload["operation_count"], 1, "{payload}");
    assert_eq!(
        payload["kinds"].as_array().map(Vec::len),
        Some(1),
        "delegated batches keep kinds while ops is empty: {payload}"
    );
    assert!(
        payload.get("verification").is_none(),
        "a dry run carries no verification report: {payload}"
    );
    assert_eq!(
        payload["warnings"],
        json!([{
            "rule": "NOT-SIMULATED",
            "severity": "warning",
            "line": 0,
            "column": 0,
            "message": message,
            "fix": "manual",
        }]),
        "one structured not-simulated warning (target-self path omitted): {payload}"
    );
    assert!(
        payload["warnings"][0].get("path").is_none(),
        "a target-self warning omits path (target {display_path}): {payload}"
    );
    assert!(
        payload.get("warnings_count").is_none(),
        "an untruncated warnings list omits warnings_count: {payload}"
    );
    assert!(
        payload.get("warnings_truncated").is_none(),
        "the single warning is not truncated: {payload}"
    );
    let elements = payload["elements"].as_array().expect("elements array");
    assert_eq!(elements.len(), 1, "{payload}");
    assert_eq!(elements[0]["op"], json!(tag), "{payload}");
    assert_eq!(elements[0]["changed"], false, "{payload}");
    assert!(
        elements[0].get("details").is_none(),
        "no free-text details note: {payload}"
    );
}

#[tokio::test]
async fn edit_dry_run_delegated_category_set_reports_elements_note_without_moving()
-> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-category-set"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Category Dry",
                "body": "# Category Dry\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ndry\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&vault.root, "category-dry");
    let before = fs::read_to_string(&path)?;

    let result = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "dry_run": true,
                "operations": [{"op": "category_set", "category": "projects"}],
            }))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let payload = result.structured_content.expect("structured payload");
    assert_delegated_dry_run_payload(
        &payload,
        &version,
        "category_set",
        "dry run: category_set not simulated — the category relocation is not validated or executed",
        &nask_core::graph::vault_relative_path(&vault, &path),
    );
    assert_eq!(fs::read_to_string(&path)?, before);
    assert!(
        !vault
            .docs_dir()
            .join("research")
            .join("category-dry.md")
            .exists(),
        "the dry run must not move the doc"
    );

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_dry_run_delegated_supersedes_reports_elements_note_without_writing()
-> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-supersedes"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let source = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Dry Source",
                "body": "# Dry Source\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let source_id = source.structured_content.expect("source")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let target = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Dry Target",
                "body": "# Dry Target\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let target_id = target.structured_content.expect("target")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &source_id).await?;
    let source_path = doc_path(&vault.root, "dry-source");
    let target_path = doc_path(&vault.root, "dry-target");
    let source_before = fs::read_to_string(&source_path)?;
    let target_before = fs::read_to_string(&target_path)?;

    let source_display = nask_core::graph::vault_relative_path(&vault, &source_path);
    for (op, tag, message) in [
        (
            "supersedes_add",
            "supersedes_add",
            "dry run: supersedes_add not simulated — the links seam writes both entities",
        ),
        (
            "supersedes_remove",
            "supersedes_remove",
            "dry run: supersedes_remove not simulated — the links seam writes both entities",
        ),
    ] {
        let result = client
            .call_tool(
                CallToolRequestParams::new("edit").with_arguments(args(&json!({
                    "target": source_id,
                    "expect_version": version,
                    "dry_run": true,
                    "operations": [{"op": op, "target": target_id}],
                }))),
            )
            .await?;
        assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
        let payload = result.structured_content.expect("structured payload");
        assert_delegated_dry_run_payload(&payload, &version, tag, message, &source_display);
        assert_eq!(fs::read_to_string(&source_path)?, source_before);
        assert_eq!(fs::read_to_string(&target_path)?, target_before);
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_dry_run_delegated_deps_reports_elements_note_without_writing() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-deps"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let source = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Dry Source",
            }))),
        )
        .await?;
    let source_id = source.structured_content.expect("source")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let blocker = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Dry Blocker",
            }))),
        )
        .await?;
    let blocker_id = blocker.structured_content.expect("blocker")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &source_id).await?;
    let source_path = nask_core::issue::find_issue_path(&vault, &source_id)?;
    let blocker_path = nask_core::issue::find_issue_path(&vault, &blocker_id)?;
    let source_before = fs::read_to_string(&source_path)?;
    let blocker_before = fs::read_to_string(&blocker_path)?;

    let source_display = nask_core::graph::vault_relative_path(&vault, &source_path);
    for (op, tag, message) in [
        (
            "deps_add",
            "deps_add",
            "dry run: deps_add not simulated — the links seam writes both entities",
        ),
        (
            "deps_remove",
            "deps_remove",
            "dry run: deps_remove not simulated — the links seam writes both entities",
        ),
    ] {
        let result = client
            .call_tool(
                CallToolRequestParams::new("edit").with_arguments(args(&json!({
                    "target": source_id,
                    "expect_version": version,
                    "dry_run": true,
                    "operations": [{"op": op, "target": blocker_id}],
                }))),
            )
            .await?;
        assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
        let payload = result.structured_content.expect("structured payload");
        assert_delegated_dry_run_payload(&payload, &version, tag, message, &source_display);
        assert_eq!(fs::read_to_string(&source_path)?, source_before);
        assert_eq!(fs::read_to_string(&blocker_path)?, blocker_before);
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_dry_run_delegated_line_reports_elements_note_without_writing() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-line"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Line Dry",
                "body": "# Line Dry\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody line\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&vault.root, "line-dry");
    let before = fs::read_to_string(&path)?;

    let result = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "dry_run": true,
                "operations": [{"op": "line_insert", "anchor": "body line", "content": "dry line"}],
            }))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let payload = result.structured_content.expect("structured payload");
    assert_delegated_dry_run_payload(
        &payload,
        &version,
        "line_insert",
        "dry run: line_insert not simulated — the line seam re-reads the target",
        &nask_core::graph::vault_relative_path(&vault, &path),
    );
    assert_eq!(fs::read_to_string(&path)?, before);

    teardown(server_handle, client).await;
    Ok(())
}

/// Wait for a fresh wall-clock second so two consecutive issue writes
/// stamp the same `now` timestamp.
async fn wait_for_fresh_second() {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock");
    let into_second = elapsed.subsec_millis();
    if into_second > 100 {
        tokio::time::sleep(std::time::Duration::from_millis(u64::from(
            1000 - into_second,
        )))
        .await;
    }
}

#[tokio::test]
async fn edit_dry_run_element_simulation_reports_post_canonical_text() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-element-simulate"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Dry Element",
                "body": "# Dry Element\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nd\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&vault.root, "dry-element");
    let before = fs::read_to_string(&path)?;
    let operations = json!([
        {"op": "section_add", "content": "## Added\n\nnew\n", "position": "end"}
    ]);

    let dry = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": true,
                "include_text": true,
            }))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let payload = dry.structured_content.expect("structured payload");
    assert_eq!(payload["dry_run"], true, "{payload}");
    assert_eq!(payload["changed"], true, "{payload}");
    assert_eq!(
        payload["version"],
        json!(version),
        "the pre-edit snapshot token stays: {payload}"
    );
    let text = payload["text"].as_str().expect("text").to_string();
    assert!(text.contains("## Added"), "{text}");
    assert!(
        text.contains(" updated"),
        "the canonical preparation rides the candidate text: {text}"
    );
    assert_eq!(fs::read_to_string(&path)?, before, "dry run writes nothing");

    let applied = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": false,
                "include_text": true,
            }))),
        )
        .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "{}",
        first_text(&applied)
    );
    let applied_payload = applied.structured_content.expect("applied payload");
    assert_eq!(
        applied_payload["text"],
        json!(text),
        "the dry-run text equals the persisted text"
    );
    assert_eq!(fs::read_to_string(&path)?, text);

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_dry_run_issue_text_element_returns_rendered_apply_text() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-issue-element"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let issue_id = create_issue(&client, "Dry Issue Element", "## Context\n\nintro\n").await?;
    let version = read_version(&client, &issue_id).await?;
    let path = nask_core::issue::find_issue_path(&vault, &issue_id)?;
    let before = fs::read_to_string(&path)?;
    let operations = json!([
        {"op": "section_add", "content": "## Added\n\nnew\n", "position": "end"}
    ]);

    wait_for_fresh_second().await;
    let dry = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": issue_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": true,
                "include_text": true,
            }))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let payload = dry.structured_content.expect("structured payload");
    assert_eq!(payload["target"], "issue", "{payload}");
    assert_eq!(payload["dry_run"], true, "{payload}");
    assert_eq!(payload["changed"], true, "{payload}");
    assert_eq!(
        payload["version"],
        json!(version),
        "the pre-edit snapshot token stays: {payload}"
    );
    let text = payload["text"].as_str().expect("text").to_string();
    assert!(text.contains("## Added"), "{text}");
    assert!(
        text.contains("body: updated"),
        "the rendered record carries the body history entry: {text}"
    );
    assert_eq!(fs::read_to_string(&path)?, before, "dry run writes nothing");

    let applied = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": issue_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": false,
                "include_text": true,
            }))),
        )
        .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "{}",
        first_text(&applied)
    );
    let applied_payload = applied.structured_content.expect("applied payload");
    assert_eq!(
        applied_payload["text"],
        json!(text),
        "the dry-run render equals the applied render"
    );
    assert_eq!(
        payload["warnings"], applied_payload["warnings"],
        "the warning delta matches apply's"
    );
    assert_eq!(fs::read_to_string(&path)?, text);

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn edit_dry_run_splice_matches_apply_conformance_delta_and_blocks() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("dry-splice-delta"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Delta Doc",
                "body": "# Delta Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nd\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&vault.root, "delta-doc");
    let before = fs::read_to_string(&path)?;
    let operations = json!([{"kind": "delete", "section": ["Delta Doc", "Summary"]}]);

    let dry = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": true,
            }))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry_payload = dry.structured_content.expect("dry payload");
    assert_eq!(dry_payload["dry_run"], true, "{dry_payload}");
    assert_eq!(dry_payload["version"], json!(version), "{dry_payload}");
    let warnings = dry_payload["warnings"].as_array().expect("warnings array");
    assert!(
        warnings.iter().any(|warning| {
            warning["rule"] == "SECTIONS"
                && warning["severity"] == "error"
                && warning["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("Summary"))
        }),
        "the introduced SECTIONS finding rides the dry run: {dry_payload}"
    );
    assert_eq!(
        fs::read_to_string(&path)?,
        before,
        "dry run writes zero bytes"
    );

    let applied = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": false,
            }))),
        )
        .await?;
    assert!(
        !applied.is_error.unwrap_or(false),
        "{}",
        first_text(&applied)
    );
    let applied_payload = applied.structured_content.expect("applied payload");
    assert_eq!(
        dry_payload["warnings"], applied_payload["warnings"],
        "the dry-run delta equals apply's field for field"
    );
    assert_eq!(
        dry_payload["warnings_count"],
        applied_payload["warnings_count"]
    );
    assert_eq!(
        dry_payload["warnings_truncated"],
        applied_payload["warnings_truncated"]
    );
    teardown(server_handle, client).await;

    // Block mode: the dry run refuses as apply does — isError with the
    // one rejection envelope, no structuredContent, zero bytes written.
    let blocked_vault = Vault::init(&temp_vault("dry-splice-delta-block"), "TEST")?;
    let (server_handle, client) = spawn_server(blocked_vault.clone()).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Blocked Doc",
                "body": "# Blocked Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nd\n\n## Related\n\nrel\n",
            }))),
        )
        .await?;
    let doc_id = created.structured_content.expect("created")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let config_path = blocked_vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path)?;
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("conformance:\n  writes: block\n");
    fs::write(&config_path, config)?;
    let version = read_version(&client, &doc_id).await?;
    let path = doc_path(&blocked_vault.root, "blocked-doc");
    let before = fs::read_to_string(&path)?;
    let operations = json!([{"kind": "delete", "section": ["Blocked Doc", "Summary"]}]);

    let dry = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": true,
            }))),
        )
        .await?;
    assert!(
        dry.is_error.unwrap_or(false),
        "block mode must refuse the dry run"
    );
    assert!(
        dry.structured_content.is_none(),
        "the refusal carries no structured content: {:?}",
        dry.structured_content
    );
    assert!(
        first_text(&dry).contains("missing required section"),
        "the refusal names the rule: {}",
        first_text(&dry)
    );
    assert_eq!(
        fs::read_to_string(&path)?,
        before,
        "refused dry run writes zero bytes"
    );

    let applied = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": doc_id,
                "expect_version": version,
                "operations": operations,
                "dry_run": false,
            }))),
        )
        .await?;
    assert!(
        applied.is_error.unwrap_or(false),
        "block mode must refuse the apply"
    );
    assert!(applied.structured_content.is_none());
    assert_eq!(
        first_text(&dry),
        first_text(&applied),
        "the dry-run refusal envelope matches apply's"
    );
    assert_eq!(
        fs::read_to_string(&path)?,
        before,
        "refused apply writes zero bytes"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// A vault whose archive policy leaves closed issue markdown files —
/// the migrated-state analogue the operator archive verb compacts.
fn archive_disabled_vault(name: &str) -> std::path::PathBuf {
    let root = temp_vault(name);
    fs::write(
        root.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: TEST\narchive:\n  archive_statuses: []\n",
    )
    .unwrap();
    root
}

#[tokio::test]
async fn issue_archive_compacts_closed_issues_and_round_trips() -> anyhow::Result<()> {
    let root = archive_disabled_vault("issue-archive-tool");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Archive me"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let opened = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Keep me"}))),
        )
        .await?;
    let open_id = opened.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // Close the first issue; the empty archive_statuses keeps its file.
    let step = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "status": "in_progress",
                "expect_version": mcp_issue_version(&client, &id).await,
            }))),
        )
        .await?;
    assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "close": "done",
                "expect_version": mcp_issue_version(&client, &id).await,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));
    assert_eq!(
        closed.structured_content.expect("closed")["status"],
        "closed"
    );
    let closed_file = root
        .join("issues/closed")
        .join(format!("{id}-archive-me.md"));
    assert!(closed_file.is_file(), "closed markdown must stay live");

    // dry_run lists the id without writing.
    let dry = client
        .call_tool(
            CallToolRequestParams::new("issue_archive")
                .with_arguments(args(&json!({"dry_run": true}))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry_json = dry.structured_content.expect("dry run");
    assert_eq!(dry_json["archived"], json!([id]), "{dry_json}");
    assert_eq!(dry_json["dry_run"], true, "{dry_json}");
    assert!(closed_file.is_file(), "dry run must not remove the file");

    // The real run compacts; a re-run is idempotent.
    let run = client
        .call_tool(CallToolRequestParams::new("issue_archive"))
        .await?;
    assert!(!run.is_error.unwrap_or(false), "{}", first_text(&run));
    assert_eq!(
        run.structured_content.expect("run")["archived"],
        json!([id])
    );
    assert!(
        !closed_file.exists(),
        "the closed markdown must be compacted"
    );
    let log = root.join("issues/.archive/closed.jsonl");
    assert!(log.is_file());
    assert_eq!(fs::read_to_string(&log)?.lines().count(), 1);
    let again = client
        .call_tool(CallToolRequestParams::new("issue_archive"))
        .await?;
    assert_eq!(
        again.structured_content.expect("re-run")["archived"],
        json!([])
    );
    assert_eq!(fs::read_to_string(&log)?.lines().count(), 1);

    // A named already-archived id reports as an idempotent no-op.
    let named = client
        .call_tool(
            CallToolRequestParams::new("issue_archive").with_arguments(args(&json!({"ids": [id]}))),
        )
        .await?;
    assert_eq!(
        named.structured_content.expect("named")["already_archived"],
        json!([id])
    );

    // A named OPEN issue is refused loudly.
    let refused = client
        .call_tool(
            CallToolRequestParams::new("issue_archive")
                .with_arguments(args(&json!({"ids": [open_id]}))),
        )
        .await?;
    assert_eq!(refused.is_error, Some(true), "{}", first_text(&refused));
    assert!(
        first_text(&refused).contains("refusing to archive"),
        "{}",
        first_text(&refused)
    );

    // Round trip: the archived id reads with a fold token; reopening
    // materializes the markdown file back (the existing restore path).
    let fold = mcp_issue_version(&client, &id).await;
    let reopen = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "reopen": true,
                "expect_version": fold,
            }))),
        )
        .await?;
    assert!(!reopen.is_error.unwrap_or(false), "{}", first_text(&reopen));
    assert!(
        root.join("issues/open")
            .join(format!("{id}-archive-me.md"))
            .is_file(),
        "reopen must materialize the markdown file"
    );

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// archive hydrate verb: MCP `archive_hydrate` parity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn archive_hydrate_materializes_the_fold_and_refuses_collisions() -> anyhow::Result<()> {
    let root = temp_vault("archive-hydrate-tool");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // Archive an issue through the normal close flow (the default policy
    // compacts closed issues into the JSONL log).
    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Hydrate me"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let step = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "status": "in_progress",
                "expect_version": mcp_issue_version(&client, &id).await,
            }))),
        )
        .await?;
    assert!(!step.is_error.unwrap_or(false), "{}", first_text(&step));
    let closed = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": id,
                "close": "done",
                "expect_version": mcp_issue_version(&client, &id).await,
            }))),
        )
        .await?;
    assert!(!closed.is_error.unwrap_or(false), "{}", first_text(&closed));
    let closed_file = root
        .join("issues/closed")
        .join(format!("{id}-hydrate-me.md"));
    assert!(!closed_file.exists(), "the close compacts the file away");

    // Dry run: the plan lists the id and its target path; nothing written.
    let dry = client
        .call_tool(
            CallToolRequestParams::new("archive_hydrate")
                .with_arguments(args(&json!({"ids": [id], "dry_run": true}))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry_json = dry.structured_content.expect("dry run");
    assert_eq!(dry_json["dry_run"], true, "{dry_json}");
    assert_eq!(dry_json["hydrated"].as_array().map(Vec::len), Some(1));
    assert!(
        dry_json["hydrated"][0]["path"]
            .as_str()
            .is_some_and(|path| path.ends_with(&format!("{id}-hydrate-me.md"))),
        "{dry_json}"
    );
    assert!(!closed_file.exists(), "dry run must not write");

    // The real run materializes the file and returns its read-back token.
    let hydrate = client
        .call_tool(
            CallToolRequestParams::new("archive_hydrate")
                .with_arguments(args(&json!({"ids": [id]}))),
        )
        .await?;
    assert!(
        !hydrate.is_error.unwrap_or(false),
        "{}",
        first_text(&hydrate)
    );
    let hydrated = hydrate.structured_content.expect("hydrate");
    assert!(
        hydrated.get("dry_run").is_none(),
        "false dry_run is omitted: {hydrated}"
    );
    assert_eq!(hydrated["hydrated"][0]["id"], json!(id), "{hydrated}");
    assert_eq!(hydrated["hydrated"][0]["status"], "closed", "{hydrated}");
    assert!(
        hydrated["hydrated"][0]["version"]
            .as_str()
            .is_some_and(|version| version.starts_with("sha256:")),
        "{hydrated}"
    );
    assert!(closed_file.is_file(), "the hydrate writes the markdown");
    // The record is kept — a re-hydrate refuses the collision.
    let again = client
        .call_tool(
            CallToolRequestParams::new("archive_hydrate")
                .with_arguments(args(&json!({"ids": [id]}))),
        )
        .await?;
    assert_eq!(again.is_error, Some(true), "{}", first_text(&again));
    // The wire message is transport-neutral: it names the options
    // (`force` / `if_missing`), never the CLI flag spellings the MCP
    // face does not have.
    let collision = first_text(&again);
    assert!(collision.contains("refusing to hydrate"), "{collision}");
    assert!(!collision.contains("--force"), "{collision}");
    assert!(!collision.contains("--if-missing"), "{collision}");
    assert!(collision.contains("force"), "{collision}");
    assert!(collision.contains("if_missing"), "{collision}");
    // `if_missing` makes the re-run an idempotent no-op.
    let skip = client
        .call_tool(
            CallToolRequestParams::new("archive_hydrate")
                .with_arguments(args(&json!({"ids": [id], "if_missing": true}))),
        )
        .await?;
    assert!(!skip.is_error.unwrap_or(false), "{}", first_text(&skip));
    let skip_json = skip.structured_content.expect("skip");
    assert_eq!(skip_json["hydrated"], json!([]), "{skip_json}");
    assert_eq!(skip_json["already_live"], json!([id]), "{skip_json}");

    // An unknown id is a loud refusal; an empty id list is rejected too.
    let unknown = client
        .call_tool(
            CallToolRequestParams::new("archive_hydrate")
                .with_arguments(args(&json!({"ids": ["TEST-nope00"]}))),
        )
        .await?;
    assert_eq!(unknown.is_error, Some(true), "{}", first_text(&unknown));
    let empty = client
        .call_tool(
            CallToolRequestParams::new("archive_hydrate").with_arguments(args(&json!({"ids": []}))),
        )
        .await?;
    assert_eq!(empty.is_error, Some(true), "{}", first_text(&empty));

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// operator reindex verb: MCP `reindex` + vault_info hints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reindex_rebuilds_and_vault_info_surfaces_staleness() -> anyhow::Result<()> {
    let root = temp_vault("reindex-tool");
    fs::write(
        root.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: TEST\nindex:\n  auto: false\n",
    )
    .unwrap();
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // Seed a doc; a missing index is still built on demand by search.
    let seed = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Seed probe"}))),
        )
        .await?;
    assert!(!seed.is_error.unwrap_or(false), "{}", first_text(&seed));
    let built = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "seed", "limit": 5}))),
        )
        .await?;
    assert!(!built.is_error.unwrap_or(false), "{}", first_text(&built));

    // A late write leaves the index stale (auto-indexing off).
    let late = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Late probe"}))),
        )
        .await?;
    assert!(!late.is_error.unwrap_or(false), "{}", first_text(&late));

    let info = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    let info = info.structured_content.expect("vault info");
    assert_eq!(info["index_stale"], true, "{info}");
    assert_eq!(
        info["index_hint"], "index: stale (run nask vault index rebuild to rebuild)",
        "{info}"
    );

    let report = client
        .call_tool(CallToolRequestParams::new("reindex"))
        .await?;
    assert!(!report.is_error.unwrap_or(false), "{}", first_text(&report));
    let report = report.structured_content.expect("reindex report");
    assert_eq!(report["documents"], 2, "{report}");
    assert!(
        report["duration_ms"].as_u64().is_some(),
        "the report carries a duration: {report}"
    );

    let info = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    let info = info.structured_content.expect("vault info");
    assert_eq!(info["index_stale"], false, "{info}");
    assert_eq!(info["index_hint"], serde_json::Value::Null, "{info}");

    // The late write is searchable now.
    let found = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "late", "scope": "docs"}))),
        )
        .await?;
    assert!(!found.is_error.unwrap_or(false), "{}", first_text(&found));
    let hits = found.structured_content.expect("hits")["hits"]
        .as_array()
        .map_or(0, Vec::len);
    assert!(hits >= 1, "reindex must make the late doc searchable");

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn vault_info_stays_available_when_the_index_is_corrupt() -> anyhow::Result<()> {
    // `vault_info` is a diagnostic surface — a corrupt
    // derived index must surface as an actionable classification (with
    // the reindex hint), never as a tool error.
    let root = temp_vault("vault-info-corrupt-index");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Seed probe"}))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let built = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": "seed", "limit": 5}))),
        )
        .await?;
    assert!(!built.is_error.unwrap_or(false), "{}", first_text(&built));

    fs::write(root.join(".nask/index/meta.json"), b"garbage not json")?;
    let info = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(
        !info.is_error.unwrap_or(false),
        "vault_info must stay available on a corrupt index: {}",
        first_text(&info)
    );
    let info = info.structured_content.expect("vault info");
    assert_eq!(info["index_stale"], true, "{info}");
    assert_eq!(
        info["index_hint"], "index: unreadable (run nask vault index rebuild to rebuild)",
        "{info}"
    );

    // The hint's repair (reindex) actually repairs.
    let report = client
        .call_tool(CallToolRequestParams::new("reindex"))
        .await?;
    assert!(!report.is_error.unwrap_or(false), "{}", first_text(&report));
    let info = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    let info = info.structured_content.expect("vault info");
    assert_eq!(info["index_stale"], false, "{info}");
    assert_eq!(info["index_hint"], serde_json::Value::Null, "{info}");

    teardown(server_handle, client).await;
    Ok(())
}

/// The `config` read tool
/// and the `config_set` mutation tool — list/get/effective/where/check,
/// validate-the-result writes, CAS, no-op stability, and refusals.
#[tokio::test]
async fn config_tools_read_and_write_with_the_shared_core_seam() -> anyhow::Result<()> {
    let root = temp_vault("config-tools");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    // list: every registry row + the version token + the action tag.
    let list = bounded_call(
        "config list",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "list"}))),
    )
    .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let list_json = list.structured_content.expect("list structured content");
    assert_eq!(list_json["action"], "list");
    let version = list_json["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let entries = list_json["entries"].as_array().expect("entries");
    assert!(
        entries
            .iter()
            .any(|entry| entry["key"] == "archive.compact_dirty_ratio"
                && entry["default"] == "unset (auto compaction off)"),
        "list carries defaults: {list_json}"
    );
    assert!(
        entries.iter().all(|entry| entry.get("version").is_none()),
        "no per-entry version: {list_json}"
    );

    // get: one row.
    let get = bounded_call(
        "config get",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(
            &json!({"action": "get", "key": "archive.compact_dirty_ratio"}),
        )),
    )
    .await?;
    assert!(!get.is_error.unwrap_or(false), "{}", first_text(&get));
    let get_json = get.structured_content.expect("get structured content");
    assert_eq!(get_json["action"], "get");
    assert_eq!(get_json["set_ability"], "set");
    assert_eq!(get_json["default"], "unset (auto compaction off)");
    assert_eq!(
        get_json["version"].as_str(),
        Some(version.as_str()),
        "get serves the config file's version token"
    );

    // get on an unknown key names close matches.
    let unknown = bounded_call(
        "config get unknown",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(
            &json!({"action": "get", "key": "archive.archive_states"}),
        )),
    )
    .await?;
    assert!(unknown.is_error.unwrap_or(false), "unknown key must fail");
    assert!(
        first_text(&unknown).contains("archive.archive_statuses"),
        "close match named: {}",
        first_text(&unknown)
    );

    // effective: the resolved runtime view (simple workflow default).
    let effective = bounded_call(
        "config effective",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "effective"}))),
    )
    .await?;
    assert!(
        !effective.is_error.unwrap_or(false),
        "{}",
        first_text(&effective)
    );
    let effective_json = effective.structured_content.expect("effective");
    assert_eq!(effective_json["workflow"]["mode"], "simple");
    assert_eq!(
        effective_json["archive"]["archive_statuses"],
        json!(["closed"])
    );
    assert!(
        effective_json["archive"].get("hard_limit").is_none(),
        "the effective view reports no retired key: {effective_json}"
    );
    assert!(
        effective_json.get("version").is_none(),
        "effective is not a file-identity view: {effective_json}"
    );
    assert!(
        effective_json["tools"]["always_enabled"]
            .as_array()
            .is_some_and(|floor| floor.iter().any(|name| name == "config")),
        "config read is on the always-enabled floor: {effective_json}"
    );

    // where + check.
    let where_is = bounded_call(
        "config where",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "where"}))),
    )
    .await?;
    let where_json = where_is.structured_content.expect("where");
    assert_eq!(where_json["exists"], true);
    assert_eq!(
        where_json["version"].as_str(),
        Some(version.as_str()),
        "where serves the config file's version token"
    );
    let check = bounded_call(
        "config check",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "check"}))),
    )
    .await?;
    let check_json = check.structured_content.expect("check");
    assert_eq!(check_json["ok"], true, "{check_json}");
    assert!(
        check_json.get("version").is_none(),
        "check is not a file-identity view: {check_json}"
    );

    // config_set: set a scalar through the shared pipeline.
    let set = bounded_call(
        "config_set",
        &client,
        CallToolRequestParams::new("config_set").with_arguments(args(&json!({
            "key": "index.auto",
            "value": "false",
            "expect_version": version,
        }))),
    )
    .await?;
    assert!(!set.is_error.unwrap_or(false), "{}", first_text(&set));
    let set_json = set.structured_content.expect("set");
    assert_eq!(set_json["changed"], true);
    assert_eq!(set_json["new"], "false");
    let after = set_json["version"]
        .as_str()
        .expect("new version")
        .to_string();
    assert_ne!(after, version, "a write mints a new token");

    // A no-op set is byte-stable and keeps the token.
    let noop = bounded_call(
        "config_set noop",
        &client,
        CallToolRequestParams::new("config_set").with_arguments(args(&json!({
            "key": "index.auto",
            "value": "false",
            "expect_version": after,
        }))),
    )
    .await?;
    let noop_json = noop.structured_content.expect("noop");
    assert!(
        noop_json.get("changed").is_none(),
        "false changed is omitted: {noop_json}"
    );
    assert_eq!(noop_json["version"], serde_json::json!(after));

    // A stale token rejects loudly with the current one.
    let stale = bounded_call(
        "config_set stale",
        &client,
        CallToolRequestParams::new("config_set").with_arguments(args(&json!({
            "key": "index.auto",
            "value": "true",
            "expect_version": "sha256:0000",
        }))),
    )
    .await?;
    assert!(stale.is_error.unwrap_or(false), "stale token must fail");
    assert!(
        first_text(&stale).contains("stale"),
        "{}",
        first_text(&stale)
    );

    // A file-only key refuses with the reason.
    let refused = bounded_call(
        "config_set refused",
        &client,
        CallToolRequestParams::new("config_set").with_arguments(args(&json!({
            "key": "tools.preset",
            "value": "safe",
            "expect_version": after,
        }))),
    )
    .await?;
    assert!(refused.is_error.unwrap_or(false), "file-only must refuse");
    assert!(
        first_text(&refused).contains("file-only"),
        "{}",
        first_text(&refused)
    );

    // The unset op removes the key (defaults resume).
    let unset = bounded_call(
        "config_set unset",
        &client,
        CallToolRequestParams::new("config_set").with_arguments(args(&json!({
            "key": "index.auto",
            "op": "unset",
            "expect_version": after,
        }))),
    )
    .await?;
    assert!(!unset.is_error.unwrap_or(false), "{}", first_text(&unset));
    assert_eq!(
        unset.structured_content.expect("unset")["op"],
        serde_json::json!("unset")
    );
    let text = fs::read_to_string(root.join(".nask/nask.yaml"))?;
    assert!(!text.contains("index"), "key removed: {text}");

    teardown(server_handle, client).await;
    Ok(())
}

/// A `doc_sections:` type key outside the effective doc schema is loud over
/// MCP: `config check` reports it and `config_set` refuses the candidate
/// without writing.
#[tokio::test]
async fn config_check_and_set_reject_unknown_doc_sections_type() -> anyhow::Result<()> {
    let root = temp_vault("doc-sections-unknown-type-mcp");
    let vault = Vault::init(&root, "TEST")?;
    let nask_yaml = root.join(".nask/nask.yaml");
    let valid = fs::read_to_string(&nask_yaml)?;
    fs::write(
        &nask_yaml,
        format!("{valid}doc_sections:\n  dco:\n    history: false\n"),
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let check = bounded_call(
        "config check unknown doc type",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "check"}))),
    )
    .await?;
    let checked = first_text(&check);
    assert!(
        checked.contains("unknown doc type") && checked.contains("dco"),
        "config check names the unknown type: {checked}"
    );

    fs::write(&nask_yaml, &valid)?;
    let list = bounded_call(
        "config list",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "list"}))),
    )
    .await?;
    let token = list.structured_content.expect("list")["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let set = bounded_call(
        "config_set unknown doc type",
        &client,
        CallToolRequestParams::new("config_set").with_arguments(args(&json!({
            "key": "doc_sections.dco.history",
            "value": "false",
            "expect_version": token,
        }))),
    )
    .await?;
    assert!(
        set.is_error.unwrap_or(false),
        "unknown doc type must refuse"
    );
    let message = first_text(&set);
    assert!(
        message.contains("unknown doc type") && message.contains("dco"),
        "the refusal names the unknown type: {message}"
    );
    assert_eq!(
        fs::read_to_string(&nask_yaml)?,
        valid,
        "a refused set writes zero bytes"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// `config` read is on the always-enabled floor —
/// a blanket deny cannot remove the inspection route — while `config_set`
/// is a normal deniable mutation, and the CLI tree enforces the same gate.
#[tokio::test]
async fn config_read_survives_a_blanket_deny_and_config_set_is_deniable() -> anyhow::Result<()> {
    let root = temp_vault("config-gating");
    let vault = Vault::init(&root, "TEST")?;
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(
        &nask_yaml,
        format!("{existing}tools:\n  deny: [config, config_set, vault_info, validate]\n"),
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let tools = client.list_all_tools().await?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(names.contains(&"config"), "config stays (floor): {names:?}");
    assert!(names.contains(&"vault_info"), "vault_info stays: {names:?}");
    assert!(names.contains(&"validate"), "validate stays: {names:?}");
    assert!(
        !names.contains(&"config_set"),
        "config_set is deniable: {names:?}"
    );

    // The floor tool still executes.
    let list = bounded_call(
        "floor config",
        &client,
        CallToolRequestParams::new("config").with_arguments(args(&json!({"action": "list"}))),
    )
    .await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    // The denied mutation is rejected as unknown.
    let denied = client
        .call_tool(
            CallToolRequestParams::new("config_set").with_arguments(args(&json!({
                "key": "index.auto",
                "value": "false",
                "expect_version": "sha256:x",
            }))),
        )
        .await;
    match denied {
        Err(_) => {}
        Ok(result) => assert!(
            result.is_error.unwrap_or(false),
            "denied config_set must fail: {}",
            first_text(&result)
        ),
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// The four porcelain mutators whose
/// ops are token-MANDATORY at the policy level expose `expect_version`
/// OPTIONAL on the wire — an omitted token must deserialize and produce
/// the typed `precondition_required` envelope, never a transport
/// `missing field` error. An empty token is the same typed path; the
/// policy requirement itself is unchanged.
#[tokio::test]
async fn mutator_wire_expect_version_is_optional_and_typed() -> anyhow::Result<()> {
    let root = temp_vault("wire-optional");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // delete: omission → typed required, nothing deleted.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Wire Optional"}))),
        )
        .await?;
    let id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let delete_omitted = client
        .call_tool(
            CallToolRequestParams::new("delete").with_arguments(args(&json!({
                "target": id,
            }))),
        )
        .await?;
    assert!(
        delete_omitted.is_error.unwrap_or(false),
        "omitted token still rejects (the op is mandatory)"
    );
    let message = first_text(&delete_omitted);
    assert!(
        message.contains("missing version token"),
        "delete omission must be the TYPED class, not a deserialize error: {message}"
    );

    // doc_rename: omission → typed required, no rename.
    let rename_omitted = client
        .call_tool(
            CallToolRequestParams::new("doc_rename").with_arguments(args(&json!({
                "id": id,
                "new_stem": "wire-optional-renamed",
            }))),
        )
        .await?;
    assert!(rename_omitted.is_error.unwrap_or(false));
    let message = first_text(&rename_omitted);
    assert!(
        message.contains("missing version token"),
        "doc_rename omission must be the TYPED class: {message}"
    );

    // issue_update: omission → typed required.
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Wire optional issue"}))),
        )
        .await?;
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let update_omitted = client
        .call_tool(
            CallToolRequestParams::new("issue_update").with_arguments(args(&json!({
                "id": issue_id,
                "priority":"PriorityUnassigned",
            }))),
        )
        .await?;
    assert!(update_omitted.is_error.unwrap_or(false));
    let message = first_text(&update_omitted);
    assert!(
        message.contains("missing version token"),
        "issue_update omission must be the TYPED class: {message}"
    );

    // config_set: omission → typed required.
    let config_omitted = client
        .call_tool(
            CallToolRequestParams::new("config_set").with_arguments(args(&json!({
                "key": "index.auto",
                "value": "false",
            }))),
        )
        .await?;
    assert!(config_omitted.is_error.unwrap_or(false));
    let message = first_text(&config_omitted);
    assert!(
        message.contains("missing version token"),
        "config_set omission must be the TYPED class: {message}"
    );

    // The typed path works for the other three with an EMPTY token too
    // (the transport convention absence form).
    for (tool, payload) in [
        ("delete", json!({"target": id, "expect_version": ""})),
        (
            "doc_rename",
            json!({"id": id, "new_stem": "wont-rename", "expect_version": ""}),
        ),
        (
            "issue_update",
            json!({"id": issue_id, "priority":"PriorityUnassigned", "expect_version": ""}),
        ),
    ] {
        let result = client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(args(&payload)))
            .await?;
        assert!(
            result.is_error.unwrap_or(false),
            "{tool} empty token still rejects (mandatory policy)"
        );
        assert!(
            first_text(&result).contains("missing version token"),
            "{tool} empty token is the typed class: {}",
            first_text(&result)
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The fix-based formatter tool (`vault_fmt`)
// ---------------------------------------------------------------------------

/// A plain-markdown file with one fixable finding: MD032 (a list not
/// preceded by a blank line).
const VAULT_FMT_FIXABLE: &str = "# Plain\n\nSome text\n- one\n- two\n\nAfter.\n";
/// The MD032 fix inserts the missing blank line before the list.
const VAULT_FMT_FIXED: &str = "# Plain\n\nSome text\n\n- one\n- two\n\nAfter.\n";

/// The fix-based formatter defaults to a CHECK run: a no-argument call
/// reports what would change and writes nothing — the write is an
/// explicit opt-in, so an exploratory call cannot rewrite the vault.
#[tokio::test]
async fn vault_fmt_defaults_to_check_and_writes_nothing() -> anyhow::Result<()> {
    let root = temp_vault("vault-fmt-check-default");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    let doc = root.join("docs").join("plain.md");
    fs::write(&doc, VAULT_FMT_FIXABLE)?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_fmt"))
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("vault_fmt result");
    assert_eq!(report["check"], serde_json::Value::Bool(true), "{report}");
    assert_eq!(report["checked"], 1, "{report}");
    assert_eq!(report["changed"], 1, "{report}");
    assert_eq!(report["written"], 0, "{report}");
    assert_eq!(
        fs::read_to_string(&doc)?,
        VAULT_FMT_FIXABLE,
        "the default check run must leave the file byte-identical"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `check: false` is the explicit write opt-in: the fix lands, the
/// per-file row carries the post-write version token, and a second
/// write run is a no-op (idempotent).
#[tokio::test]
async fn vault_fmt_writes_only_on_the_explicit_opt_in() -> anyhow::Result<()> {
    let root = temp_vault("vault-fmt-write");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    let doc = root.join("docs").join("plain.md");
    fs::write(&doc, VAULT_FMT_FIXABLE)?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(
            CallToolRequestParams::new("vault_fmt").with_arguments(args(&json!({"check": false}))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("vault_fmt result");
    assert!(
        report.get("check").is_none(),
        "false check is omitted: {report}"
    );
    assert_eq!(report["changed"], 1, "{report}");
    assert_eq!(report["written"], 1, "{report}");
    let file = &report["files"][0];
    assert_eq!(file["path"], "docs/plain.md", "{report}");
    assert_eq!(file["wrote"], serde_json::Value::Bool(true), "{report}");
    assert!(
        file["version"]
            .as_str()
            .is_some_and(|version| version.starts_with("sha256:")),
        "the written file carries its post-write token: {report}"
    );
    assert_eq!(
        fs::read_to_string(&doc)?,
        VAULT_FMT_FIXED,
        "the fix is on disk"
    );

    // Second write run: nothing left to change.
    let second = client
        .call_tool(
            CallToolRequestParams::new("vault_fmt").with_arguments(args(&json!({"check": false}))),
        )
        .await?;
    assert!(!second.is_error.unwrap_or(false), "{}", first_text(&second));
    let second = second.structured_content.expect("second vault_fmt result");
    assert_eq!(second["changed"], 0, "{second}");
    assert_eq!(second["unchanged"], 1, "{second}");
    assert_eq!(second["written"], 0, "{second}");

    teardown(server_handle, client).await;
    Ok(())
}

/// An unknown `rules` id is a run-level failure: it surfaces on the
/// domain-error channel (the `{applied: false, ...}` envelope) and
/// nothing is written.
#[tokio::test]
async fn vault_fmt_unknown_rule_is_a_domain_refusal() -> anyhow::Result<()> {
    let root = temp_vault("vault-fmt-unknown-rule");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    let doc = root.join("docs").join("plain.md");
    fs::write(&doc, VAULT_FMT_FIXABLE)?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(
            CallToolRequestParams::new("vault_fmt")
                .with_arguments(args(&json!({"check": false, "rules": ["MD999"]}))),
        )
        .await?;
    assert!(
        result.is_error.unwrap_or(false),
        "an unknown rule id must be refused"
    );
    let text = first_text(&result);
    let parsed: serde_json::Value =
        serde_json::from_str(&text).expect("the refusal is the ONE envelope JSON");
    assert_eq!(parsed["applied"], serde_json::Value::Bool(false), "{text}");
    assert!(
        parsed["error"]
            .as_str()
            .is_some_and(|error| error.contains("MD999")),
        "the refusal names the unknown id: {text}"
    );
    assert_eq!(
        fs::read_to_string(&doc)?,
        VAULT_FMT_FIXABLE,
        "a refused run writes nothing"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// `paths` scopes the run to the named files (the same resolution as the
/// CLI positional paths).
#[tokio::test]
async fn vault_fmt_paths_scope_the_run() -> anyhow::Result<()> {
    let root = temp_vault("vault-fmt-paths");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    fs::write(root.join("docs").join("plain.md"), VAULT_FMT_FIXABLE)?;
    fs::write(
        root.join("docs").join("other.md"),
        "# Other\n\nSome text\n- one\n\nAfter.\n",
    )?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(
            CallToolRequestParams::new("vault_fmt")
                .with_arguments(args(&json!({"paths": ["docs/plain.md"]}))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let report = result.structured_content.expect("vault_fmt result");
    assert_eq!(report["checked"], 1, "{report}");
    assert_eq!(report["files"][0]["path"], "docs/plain.md", "{report}");

    teardown(server_handle, client).await;
    Ok(())
}

/// The per-call content policy: results over the fixed size gate ship a compact,
/// machine-useful summary in `content` (the serialized payload stays in
/// `structuredContent`); the per-call `full_payload: true` escape hatch
/// returns the full serialized JSON in `content` regardless of size; a
/// small result keeps the serialized JSON. The gate is the shared
/// result boundary, so the probes below exercise the mutation surface
/// (`read`, `edit`) AND non-read/edit tools (`list`, `elements`).
#[tokio::test]
async fn content_policy_gates_large_results_and_the_escape_hatch_restores_them()
-> anyhow::Result<()> {
    let root = temp_vault("content-policy");
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;

    // A doc well over the gate, with a large body.
    let mut body = String::new();
    for i in 200..600 {
        let _ = writeln!(body, "line {i:03} payload probe text");
    }
    fs::write(
        doc_path(&vault.root, "payload"),
        format!(
            "---\nid: TEST-pay001\ntype: doc\ntitle: Payload\ncreated: now\nupdated: now\n---\n\n# Payload\n\n## Details\n\n{body}"
        ),
    )?;
    // A wide listing: many small docs, so `list` crosses the gate.
    for index in 0..30 {
        fs::write(
            vault.docs_dir().join(format!("listed-{index:02}.md")),
            format!(
                "---\nid: TEST-lst{index:03}\ntype: doc\ntitle: Listed {index}\ncreated: now\nupdated: now\n---\n\n# Listed {index}\n\nbody\n"
            ),
        )?;
    }
    // An element-rich doc, so `elements` crosses the gate.
    let mut links = String::new();
    for i in 0..120 {
        let _ = writeln!(links, "- [[listed-{:02}]] item {i}", i % 30);
    }
    fs::write(
        doc_path(&vault.root, "elements"),
        format!(
            "---\nid: TEST-el0001\ntype: doc\ntitle: Elements\ncreated: now\nupdated: now\n---\n\n# Elements\n\n## Links\n\n{links}"
        ),
    )?;

    let (server_handle, client) = spawn_server(vault).await;

    // The summary of one gated result: JSON, machine-useful fields, and
    // compact relative to the payload it stands in for.
    let summary_of = |result: &rmcp::model::CallToolResult| -> serde_json::Value {
        let text = first_text(result);
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("the gated content is a JSON summary ({error}): {text}"))
    };
    let payload_bytes = |result: &rmcp::model::CallToolResult| -> usize {
        serde_json::to_string(
            result
                .structured_content
                .as_ref()
                .expect("structured content"),
        )
        .expect("serializes")
        .len()
    };

    // 1) `read` (mutation surface): summary in content, payload intact.
    let result = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(args(&json!({"target": "TEST-pay001"}))),
        )
        .await?;
    assert!(!result.is_error.unwrap_or(false), "{}", first_text(&result));
    let payload = result
        .structured_content
        .clone()
        .expect("structured content");
    let payload_len = payload_bytes(&result);
    assert!(
        payload_len > 2048,
        "the fixture read is gated: {payload_len}"
    );
    let summary = summary_of(&result);
    assert_eq!(summary["summary"], true, "{summary}");
    assert_eq!(summary["location"], "structuredContent", "{summary}");
    assert_eq!(summary["bytes"], payload_len, "{summary}");
    assert_eq!(summary["version"], payload["version"], "{summary}");
    assert!(
        summary["keys"]
            .as_array()
            .is_some_and(|keys| keys.iter().any(|key| key == "lines")),
        "the summary points at the payload's top-level keys: {summary}"
    );
    assert!(
        summary["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("full_payload")),
        "the hint names the escape hatch: {summary}"
    );
    assert!(
        first_text(&result).len() < 1024,
        "the summary stays compact: {}",
        first_text(&result).len()
    );

    // 2) The escape hatch returns the full serialized JSON in `content`.
    let full = client
        .call_tool(CallToolRequestParams::new("read").with_arguments(args(
            &json!({"target": "TEST-pay001", "full_payload": true}),
        )))
        .await?;
    assert!(!full.is_error.unwrap_or(false), "{}", first_text(&full));
    assert_eq!(
        first_text(&full),
        serde_json::to_string(&full.structured_content.clone().expect("structured content"))
            .expect("serializes"),
        "the escape hatch restores the serialized payload in content"
    );

    // 3) A small result keeps the serialized JSON (below the gate).
    let small = client
        .call_tool(
            CallToolRequestParams::new("elements")
                .with_arguments(args(&json!({"target": "TEST-el0001", "view": "related"}))),
        )
        .await?;
    assert!(payload_bytes(&small) < 2048);
    assert_eq!(
        first_text(&small),
        serde_json::to_string(
            &small
                .structured_content
                .clone()
                .expect("structured content")
        )
        .expect("serializes"),
        "small results keep the serialized JSON in content"
    );

    // 4) Non-read/edit probes: `list` and `elements` gate too, and
    // the escape hatch restores each.
    for (tool, base, full_args) in [
        (
            "list",
            json!({"kind": "doc", "limit": 40}),
            json!({"kind": "doc", "limit": 40, "full_payload": true}),
        ),
        (
            "elements",
            json!({"target": "TEST-el0001", "view": "wikilink", "section": ["Elements", "Links"], "limit": 200}),
            json!({"target": "TEST-el0001", "view": "wikilink", "section": ["Elements", "Links"], "limit": 200, "full_payload": true}),
        ),
    ] {
        let gated = client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(args(&base)))
            .await?;
        assert!(
            !gated.is_error.unwrap_or(false),
            "{tool}: {}",
            first_text(&gated)
        );
        let bytes = payload_bytes(&gated);
        assert!(bytes > 2048, "{tool} crosses the gate: {bytes}");
        assert_eq!(summary_of(&gated)["bytes"], bytes, "{tool}");
        let restored = client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(args(&full_args)))
            .await?;
        assert!(
            !restored.is_error.unwrap_or(false),
            "{tool}: {}",
            first_text(&restored)
        );
        assert_eq!(
            first_text(&restored),
            serde_json::to_string(
                &restored
                    .structured_content
                    .clone()
                    .expect("structured content")
            )
            .expect("serializes"),
            "{tool}: the escape hatch restores the serialized payload"
        );
    }

    // 5) A `search_replace` edit over the gate honours the same boundary
    // (the result stays small by default; include_text: true lifts it
    // over the gate).
    let read_version = payload["version"].as_str().expect("version").to_string();
    let spliced = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": "TEST-pay001",
                "expect_version": read_version,
                "include_text": true,
                "operations": [{"op": "search_replace", "anchor": "line 300 payload probe text", "content": "line 300 replaced"}],
            }))),
        )
        .await?;
    assert!(
        !spliced.is_error.unwrap_or(false),
        "{}",
        first_text(&spliced)
    );
    let edit_bytes = payload_bytes(&spliced);
    assert!(edit_bytes > 2048, "the edit result is gated: {edit_bytes}");
    assert_eq!(summary_of(&spliced)["bytes"], edit_bytes);

    teardown(server_handle, client).await;
    Ok(())
}

/// The effective workflow half of `vault_info`: the served
/// payload carries the vault's status machine and issue type map, so an
/// agent never has to infer FSM transitions or valid types from errors.
#[tokio::test]
async fn vault_info_serves_the_effective_workflow_and_type_map() -> anyhow::Result<()> {
    let root = temp_vault("vault-info-workflow");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    assert!(!result.is_error.unwrap_or(false));
    let info = result
        .structured_content
        .expect("vault_info returns structured content");
    let machine = &info["workflow"]["status_machine"];
    assert_eq!(machine["fsm"], true, "the default machine enforces: {info}");
    assert_eq!(
        machine["statuses"],
        serde_json::json!(["open", "in_progress", "blocked", "deferred", "closed"])
    );
    assert_eq!(
        machine["sequence"],
        serde_json::json!(["open", "in_progress", "closed"])
    );
    assert_eq!(
        machine["close_sources"],
        serde_json::json!(["in_progress"]),
        "the simple close wall: {info}"
    );
    let open_rule = machine["exit_rules"]
        .as_array()
        .expect("exit rules serialize as an array")
        .iter()
        .find(|rule| rule["from"] == "open")
        .expect("open carries its rule");
    assert_eq!(
        open_rule["to"],
        serde_json::json!(["open", "in_progress", "blocked", "deferred"])
    );

    let types = info["workflow"]["issue_types"]
        .as_array()
        .expect("the type map serializes as an array");
    let names: Vec<&str> = types
        .iter()
        .map(|entry| entry["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, ["bug", "epic", "feature", "sub-issue", "task"]);
    let sub_issue = types
        .iter()
        .find(|entry| entry["name"] == "sub-issue")
        .expect("sub-issue is in the default map");
    assert_eq!(sub_issue["leaf"], true, "the leaf rule is served: {info}");
    assert_eq!(sub_issue["initial"], "open");
    let epic = types
        .iter()
        .find(|entry| entry["name"] == "epic")
        .expect("epic is in the default map");
    assert_eq!(epic["done_when_children_done"], true);

    teardown(server_handle, client).await;
    Ok(())
}

/// The workflow half reports the EFFECTIVE machine: a vault configured
/// with the full FSM serves the configured sequence and close wall, not
/// the built-in default.
#[tokio::test]
async fn vault_info_serves_a_configured_fsm_vault() -> anyhow::Result<()> {
    let root = temp_vault("vault-info-workflow-fsm");
    enable_fsm(&root);
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await?;
    let info = result.structured_content.expect("structured content");
    let machine = &info["workflow"]["status_machine"];
    assert_eq!(
        machine["sequence"],
        serde_json::json!([
            "open",
            "in_progress",
            "review",
            "fix",
            "re_review",
            "integrate",
            "closed"
        ]),
        "the configured sequence is served: {info}"
    );
    assert_eq!(machine["close_sources"], serde_json::json!(["integrate"]));
    assert_eq!(machine["escape_hatches"], serde_json::json!(["deferred"]));

    teardown(server_handle, client).await;
    Ok(())
}

/// A vault whose discovery spelling detours through an existing sibling —
/// `<base>/<name>-sibling/../<name>`, the raw `..` root form a field
/// session can hand discovery (e.g. `NASK_VAULT=.../repos/nask/../nask-dev`)
/// — must not change how doc targets resolve. Returns the canonical vault
/// directory and the raw spelling.
fn dotdot_vault(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let real = temp_vault(name);
    let sibling = nask_core::test_support::scratch_path(format!(
        "{}-sibling",
        real.file_name().expect("vault dir name").to_string_lossy()
    ));
    fs::create_dir_all(&sibling).expect("sibling dir");
    let raw = sibling
        .join("..")
        .join(real.file_name().expect("vault dir name"));
    (real, raw)
}

/// `read` with a `..`-form vault root: the raw reported path, the
/// vault-relative path, the stem, and the id must all resolve.
#[tokio::test]
async fn dotdot_vault_root_serves_path_addressed_reads() -> anyhow::Result<()> {
    let (vault_root, raw) = dotdot_vault("dotdot-root-read");
    let vault = Vault::discover(&raw)?;
    assert_eq!(
        vault.root,
        fs::canonicalize(&vault_root)?,
        "discovery must normalise the `..` spelling away"
    );
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Dotdot Root Read",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created = created.structured_content.expect("create payload");
    let id = created["id"].as_str().expect("id").to_string();
    let reported = created["path"].as_str().expect("path").to_string();
    let stem = std::path::Path::new(&reported)
        .file_stem()
        .expect("stem")
        .to_string_lossy()
        .to_string();
    let relative = format!("docs/knowledge/{stem}.md");

    for target in [&reported, &relative, &stem, &id] {
        let read = client
            .call_tool(
                CallToolRequestParams::new("read").with_arguments(args(&json!({"target": target}))),
            )
            .await?;
        assert!(
            !read.is_error.unwrap_or(false),
            "read {target:?}: {}",
            first_text(&read)
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// Element-op writes with a `..`-form vault root: addressing the doc by
/// the reported path, the vault-relative path, the stem, and the id must
/// all succeed — the write seam must not choke on the root's spelling.
#[tokio::test]
async fn dotdot_vault_root_serves_element_writes() -> anyhow::Result<()> {
    let (_real, raw) = dotdot_vault("dotdot-root-write");
    let vault = Vault::discover(&raw)?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Dotdot Root Write",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created = created.structured_content.expect("create payload");
    let id = created["id"].as_str().expect("id").to_string();
    let reported = created["path"].as_str().expect("path").to_string();
    let stem = std::path::Path::new(&reported)
        .file_stem()
        .expect("stem")
        .to_string_lossy()
        .to_string();
    let relative = format!("docs/knowledge/{stem}.md");

    for (n, target) in [&id, &stem, &relative, &reported].into_iter().enumerate() {
        let version = mcp_doc_version(&client, &id).await;
        let written = call_edit_elements(
            &client,
            target,
            &version,
            json!([{"op": "section_add", "position": "end",
                    "content": format!("## Probe {n}\n\nprobe body {n}\n")}]),
            false,
        )
        .await?;
        assert!(
            !written.is_error.unwrap_or(false),
            "element-op write by {target:?}: {}",
            first_text(&written)
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

/// `delete` with a `..`-form vault root: addressing the doc by its id and
/// by the reported path must both succeed.
#[tokio::test]
async fn dotdot_vault_root_serves_delete() -> anyhow::Result<()> {
    let (_real, raw) = dotdot_vault("dotdot-root-delete");
    let vault = Vault::discover(&raw)?;
    let (server_handle, client) = spawn_server(vault).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "changelog",
                "title": "Dotdot Root Delete",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created = created.structured_content.expect("create payload");
    let id = created["id"].as_str().expect("id").to_string();
    let reported = created["path"].as_str().expect("path").to_string();

    for target in [&id, &reported] {
        let version = mcp_doc_version(&client, &id).await;
        let deleted = client
            .call_tool(
                CallToolRequestParams::new("delete").with_arguments(args(&json!({
                    "target": target,
                    "expect_version": version,
                }))),
            )
            .await?;
        assert!(
            !deleted.is_error.unwrap_or(false),
            "delete by {target:?}: {}",
            first_text(&deleted)
        );
        // Restore so the second delete form addresses a live doc again.
        let restored = client
            .call_tool(
                CallToolRequestParams::new("restore").with_arguments(args(&json!({"target": &id}))),
            )
            .await?;
        assert!(
            !restored.is_error.unwrap_or(false),
            "restore after delete by {target:?}: {}",
            first_text(&restored)
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}

#[tokio::test]
async fn comments_tool_lists_shows_adds_and_updates_on_docs_and_issues() -> anyhow::Result<()> {
    let root = temp_vault("comments-tool");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    // A doc and an issue to thread comments on.
    let doc = client
        .call_tool(
            CallToolRequestParams::new("doc_create")
                .with_arguments(args(&json!({"doc_type": "doc", "title": "Comment host"}))),
        )
        .await?;
    let doc_id = doc.structured_content.expect("doc")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let issue = client
        .call_tool(
            CallToolRequestParams::new("issue_create")
                .with_arguments(args(&json!({"title": "Comment host"}))),
        )
        .await?;
    let issue_id = issue.structured_content.expect("issue")["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    for target in [&doc_id, &issue_id] {
        // Empty thread first.
        let listed = client
            .call_tool(
                CallToolRequestParams::new("comments")
                    .with_arguments(args(&json!({"target": target, "op": "list"}))),
            )
            .await?;
        assert!(!listed.is_error.unwrap_or(false), "{}", first_text(&listed));
        let info = listed.structured_content.expect("list payload");
        assert_eq!(info["op"], "list");
        assert_eq!(info["comments"].as_array().map(Vec::len), Some(0));

        // Add two comments; the second replies to the first.
        let added = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "add",
                    "body": "First"
                }))),
            )
            .await?;
        assert!(!added.is_error.unwrap_or(false), "{}", first_text(&added));
        let info = added.structured_content.expect("add payload");
        assert_eq!(info["op"], "add");
        assert_eq!(info["comment"]["id"], "c1");
        assert_eq!(info["changed"], true);
        let replied = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "add",
                    "body": "Reply",
                    "reply_to": "c1"
                }))),
            )
            .await?;
        assert!(
            !replied.is_error.unwrap_or(false),
            "{}",
            first_text(&replied)
        );
        let replied_info = replied.structured_content.expect("reply payload");
        assert_eq!(replied_info["comment"]["id"], "c1-r1");
        let version = replied_info["version"]
            .as_str()
            .expect("post-add token")
            .to_string();

        // The read-one path: show by id returns the comment verbatim.
        let shown = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "show",
                    "comment_id": "c1-r1"
                }))),
            )
            .await?;
        assert!(!shown.is_error.unwrap_or(false), "{}", first_text(&shown));
        let info = shown.structured_content.expect("show payload");
        assert_eq!(info["comments"].as_array().map(Vec::len), Some(1));
        assert_eq!(info["comment"]["body"], "Reply");

        // Update replaces the body and preserves the identity.
        let updated = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "update",
                    "comment_id": "c1",
                    "body": "Revised",
                    "expect_version": version
                }))),
            )
            .await?;
        assert!(
            !updated.is_error.unwrap_or(false),
            "{}",
            first_text(&updated)
        );
        let info = updated.structured_content.expect("update payload");
        assert_eq!(info["op"], "update");
        assert_eq!(info["comment"]["id"], "c1");
        assert_eq!(info["comment"]["body"], "Revised");
        // The refreshed index carries both entries (the top-level comment
        // and its reply), bodies excluded.
        assert_eq!(info["comments"].as_array().map(Vec::len), Some(2));
        assert_eq!(info["comments"][1]["reply_to"], "c1", "{info}");

        // A comment body heading can be added, demoted, and removed through
        // the update op — the supported repair path for a body heading.
        let mut current_version = info["version"]
            .as_str()
            .expect("post-update token")
            .to_string();
        for body in ["## Section\n\nRevised", "### Section\n\nRevised", "Revised"] {
            let updated = client
                .call_tool(
                    CallToolRequestParams::new("comments").with_arguments(args(&json!({
                        "target": target,
                        "op": "update",
                        "comment_id": "c1",
                        "body": body,
                        "expect_version": current_version
                    }))),
                )
                .await?;
            assert!(
                !updated.is_error.unwrap_or(false),
                "{body}: {}",
                first_text(&updated)
            );
            let payload = updated.structured_content.expect("heading update payload");
            assert_eq!(payload["comment"]["body"], body, "{body}: {payload}");
            current_version = payload["version"]
                .as_str()
                .expect("post-heading-update token")
                .to_string();
        }

        // A stale token rejects loudly.
        let stale = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "update",
                    "comment_id": "c1",
                    "body": "nope",
                    "expect_version": "sha256:0000"
                }))),
            )
            .await?;
        assert!(stale.is_error.unwrap_or(false), "stale token must reject");

        // The token contract is op-aware: `update` is token-mandatory,
        // so an absent token rejects with the typed precondition class.
        let no_token = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "update",
                    "comment_id": "c1",
                    "body": "no token"
                }))),
            )
            .await?;
        assert!(
            no_token.is_error.unwrap_or(false),
            "update without a token must reject (token-mandatory class)"
        );
        assert!(
            first_text(&no_token).contains("missing version token"),
            "the rejection names the missing token: {}",
            first_text(&no_token)
        );

        // An unknown id rejects loudly on show.
        let missing = client
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": target,
                    "op": "show",
                    "comment_id": "c9"
                }))),
            )
            .await?;
        assert!(missing.is_error.unwrap_or(false), "unknown id must reject");
    }

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

/// The `comments` tool's `expect_version` schema must state the
/// op-aware token contract: `update` is token-mandatory and `add` is the
/// relaxed append class. A description that presents the token as
/// unconditionally optional is a false contract — it would tell a client
/// to omit the token on the one op that requires it.
#[tokio::test]
async fn comments_tool_expect_version_description_states_the_op_aware_contract()
-> anyhow::Result<()> {
    let (server_handle, client) =
        spawn_server(Vault::init(&temp_vault("comments-desc"), "TEST")?).await;
    let tools = client.list_all_tools().await?;
    let tool = tools
        .iter()
        .find(|tool| tool.name == "comments")
        .expect("comments tool");
    let schema = serde_json::to_value(&tool.input_schema).expect("comments input schema");
    let description = schema["properties"]["expect_version"]["description"]
        .as_str()
        .expect("expect_version description");
    let flat = description.replace('\n', " ");
    assert!(
        flat.contains("required on update"),
        "the description must state that `update` requires the token: {description}"
    );
    assert!(
        flat.contains("Optional on add"),
        "the description must state the relaxed `add` class: {description}"
    );
    assert!(
        !flat.contains("Optional:"),
        "the description must not present the token as unconditionally optional: {description}"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// A hand-written register entry bounds every MCP surface that would write
/// nask metadata into the repository-authored file: `delete` and `restore`
/// refuse by name, `doc_import` reports `already_managed`, `comments` serves
/// an empty thread for `list` and refuses `add`. The bytes never move.
#[tokio::test]
async fn registered_file_is_bounded_across_the_mcp_surfaces() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("registered-surfaces"), "TEST")?;
    fs::write(
        vault.root.join("README.md"),
        "# Readme\n\n## Comments\n\nAuthored prose, not a thread.\n",
    )?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path)?;
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(&config_path, config)?;
    let before = fs::read(vault.root.join("README.md"))?;

    let (server_handle, client) = spawn_server(vault.clone()).await;

    let delete = client
        .call_tool(
            CallToolRequestParams::new("delete")
                .with_arguments(args(&json!({"target": "./README.md"}))),
        )
        .await?;
    assert!(delete.is_error.unwrap_or(false), "delete must refuse");
    assert!(
        first_text(&delete).contains("registered file"),
        "delete names the register: {}",
        first_text(&delete)
    );

    let restore = client
        .call_tool(
            CallToolRequestParams::new("restore")
                .with_arguments(args(&json!({"target": "README.md"}))),
        )
        .await?;
    assert!(restore.is_error.unwrap_or(false), "restore must refuse");
    assert!(
        first_text(&restore).contains("registered file"),
        "restore names the register: {}",
        first_text(&restore)
    );

    let import = client
        .call_tool(
            CallToolRequestParams::new("doc_import")
                .with_arguments(args(&json!({"paths": ["README.md"]}))),
        )
        .await?;
    assert!(!import.is_error.unwrap_or(false), "{}", first_text(&import));
    let files = import.structured_content.expect("structured content")["files"]
        .as_array()
        .expect("files array")
        .clone();
    assert_eq!(
        files[0]["outcome"], "already_managed",
        "the import reports the register entry: {files:?}"
    );

    let list = call_comments(&client, json!({"target": "./README.md", "op": "list"})).await?;
    assert!(!list.is_error.unwrap_or(false), "{}", first_text(&list));
    let listed = list.structured_content.expect("structured content");
    assert!(
        listed["comments"].as_array().is_some_and(Vec::is_empty),
        "the authored heading is not a thread: {listed}"
    );
    assert_eq!(listed["total"].as_u64(), Some(0));

    let add = call_comments(
        &client,
        json!({"target": "./README.md", "op": "add", "body": "hello"}),
    )
    .await?;
    assert!(add.is_error.unwrap_or(false), "comment add must refuse");
    assert!(
        first_text(&add).contains("registered file"),
        "comment add names the register: {}",
        first_text(&add)
    );

    assert_eq!(
        fs::read(vault.root.join("README.md"))?,
        before,
        "every MCP surface left the file byte-identical"
    );
    teardown(server_handle, client).await;
    Ok(())
}

/// A register key has no trash record, so `restore` keeps the issue stage
/// open for the same raw reference: an issue whose id matches the key's
/// stem restores through the `.md` spelling, while the register entry
/// itself stays refused by name.
#[tokio::test]
async fn restore_serves_a_trashed_issue_behind_a_register_key_spelling() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("restore-register-issue"), "TEST")?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Register restore over the wire",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let issue_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let version = mcp_issue_version(&client, &issue_id).await;
    let deleted = client
        .call_tool(
            CallToolRequestParams::new("delete").with_arguments(args(&json!({
                "target": issue_id,
                "expect_version": version,
            }))),
        )
        .await?;
    assert!(
        !deleted.is_error.unwrap_or(false),
        "{}",
        first_text(&deleted)
    );

    let key = format!("{issue_id}.md");
    fs::write(vault.root.join(&key), "# Managed\n")?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path)?;
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config = format!("{config}managed_paths:\n  {key}: raw\n");
    fs::write(&config_path, config)?;
    let before = fs::read(vault.root.join(&key))?;

    // The register key spelling names the trashed issue: the doc stage's
    // register clause is a miss for the combined restore, not a verdict.
    let restore = client
        .call_tool(
            CallToolRequestParams::new("restore").with_arguments(args(&json!({
                "target": key,
            }))),
        )
        .await?;
    assert!(
        !restore.is_error.unwrap_or(false),
        "restore: {}",
        first_text(&restore)
    );
    let restored = restore.structured_content.expect("restore");
    assert_eq!(restored["kind"], "issue");
    assert_eq!(restored["id"], issue_id.as_str());

    // The register entry is still not restorable for its own sake.
    let refused = client
        .call_tool(
            CallToolRequestParams::new("restore").with_arguments(args(&json!({
                "target": format!("./{key}"),
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "the register entry is not restorable"
    );
    assert!(
        first_text(&refused).contains("registered file"),
        "the register clause stands with no trashed namesake: {}",
        first_text(&refused)
    );
    assert_eq!(fs::read(vault.root.join(&key))?, before);

    teardown(server_handle, client).await;
    Ok(())
}

/// A register entry's identity and type ride every served read view, and
/// the `doc_sections` gate attributes the entry's declared type: a
/// registered `README.md` carrying a stale `id:`/`type:` block reports no
/// id from `read`'s `meta`, `toc` and `links` views and the declared type
/// on `meta`; on a second register entry that carries no frontmatter,
/// `edit`'s `related_add` lands under a `doc` override while a `raw`
/// override refuses it by the declared type.
#[tokio::test]
async fn register_identity_and_declared_type_ride_the_read_and_edit_surfaces() -> anyhow::Result<()>
{
    let vault = Vault::init(&temp_vault("register-stale-identity"), "TEST")?;
    fs::write(
        vault.root.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\ntitle: \"Readme\"\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Readme\n\nAuthored body.\n\n## Details\n\nProse.\n",
    )?;
    fs::write(vault.root.join("GUIDE.md"), "# Guide\n\nAuthored body.\n")?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n  GUIDE.md: raw\n"),
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    for view in ["meta", "toc", "links"] {
        let out = client
            .call_tool(
                CallToolRequestParams::new("read")
                    .with_arguments(args(&json!({"target": "./README.md", "view": view}))),
            )
            .await?;
        assert!(!out.is_error.unwrap_or(false), "{}", first_text(&out));
        let payload = out.structured_content.expect("payload");
        assert!(
            payload.get("id").is_none(),
            "the register entry is the identity on view {view}: {payload}"
        );
        if view == "meta" {
            assert_eq!(payload["doc_type"], "raw", "{payload}");
        }
        if view == "toc" {
            assert!(
                payload["note"]
                    .as_str()
                    .is_some_and(|note| note.contains("doc type raw")),
                "the note names the declared type: {payload}"
            );
        }
    }

    // The rule is the register's, not the doc family's: a managed doc
    // still reports its id on the same views.
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Managed",
                "body": "# Managed\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let managed_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    for view in ["meta", "toc", "links"] {
        let out = client
            .call_tool(
                CallToolRequestParams::new("read")
                    .with_arguments(args(&json!({"target": managed_id, "view": view}))),
            )
            .await?;
        assert!(!out.is_error.unwrap_or(false), "{}", first_text(&out));
        let payload = out.structured_content.expect("payload");
        assert_eq!(
            payload["id"], managed_id,
            "a managed doc keeps its id on view {view}: {payload}"
        );
    }

    // The `doc_sections` gate reads the declared type: a `doc` override
    // does not bound the `raw` entry, so the write lands.
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}doc_sections:\n  doc:\n    related: false\n"),
    )?;
    let version = mcp_doc_version(&client, "./GUIDE.md").await;
    let added = call_edit_elements(
        &client,
        "./GUIDE.md",
        &version,
        json!([{ "op": "related_add", "uri": "https://example.net" }]),
        false,
    )
    .await?;
    assert!(
        !added.is_error.unwrap_or(false),
        "a `doc` override does not bound a `raw` entry: {}",
        first_text(&added)
    );
    assert!(
        fs::read_to_string(vault.root.join("GUIDE.md"))?.contains("https://example.net"),
        "the entry lands in the register entry's file"
    );

    // The declared type's own override bounds the write and names it.
    let config = fs::read_to_string(&config_path)?;
    let config = config.replace(
        "doc_sections:\n  doc:\n    related: false\n",
        "doc_sections:\n  raw:\n    related: false\n",
    );
    fs::write(&config_path, config)?;
    let version = mcp_doc_version(&client, "./GUIDE.md").await;
    let refused = call_edit_elements(
        &client,
        "./GUIDE.md",
        &version,
        json!([{ "op": "related_add", "uri": "https://example.org" }]),
        false,
    )
    .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "a `raw` override bounds the entry"
    );
    assert!(
        first_text(&refused).contains("related section is disabled for doc type raw"),
        "the gate names the declared type: {}",
        first_text(&refused)
    );
    assert!(
        !fs::read_to_string(vault.root.join("GUIDE.md"))?.contains("https://example.org"),
        "a refused write lands nothing"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The `elements` tool reports a register entry's identity: on a registered
/// file that still carries a stale `id:` block, the `map`, `related` and
/// `codeblock` views report the caller's reference — never the frontmatter
/// id — while a frontmatter-free register entry reports its reference too
/// and a managed docs-tree doc reports its own id.
#[tokio::test]
async fn element_listings_report_the_register_entry_not_the_stale_block() -> anyhow::Result<()> {
    let vault = Vault::init(&temp_vault("register-elements"), "TEST")?;
    fs::write(
        vault.root.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\ntitle: \"Readme\"\n---\n\n\
         # Readme\n\n## Code\n\n```rust\nfn main() {}\n```\n\n\
         ## Related\n\n- [Example](https://example.com)\n",
    )?;
    fs::write(
        vault.root.join("GUIDE.md"),
        "# Guide\n\n## Code\n\n```rust\nfn guide() {}\n```\n\n\
         ## Related\n\n- [Guide](https://example.com/guide)\n",
    )?;
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n  GUIDE.md: raw\n"),
    )?;
    let (server_handle, client) = spawn_server(vault.clone()).await;
    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Managed",
                "body": "# Managed\n\n## Summary\n\ns\n\n## Context\n\nc\n\n\
                         ## Details\n\n```rust\nfn managed() {}\n```\n\n\
                         ## Related\n\n- [Managed](https://example.com/managed)\n",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let managed_id = created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    for view in ["map", "related", "codeblock"] {
        for (reference, expected) in [
            ("README", "README"),
            ("./README.md", "./README.md"),
            ("GUIDE", "GUIDE"),
            (managed_id.as_str(), managed_id.as_str()),
        ] {
            let listed = client
                .call_tool(
                    CallToolRequestParams::new("elements").with_arguments(args(&json!({
                        "target": reference, "view": view
                    }))),
                )
                .await?;
            assert!(
                !listed.is_error.unwrap_or(false),
                "{view} on {reference}: {}",
                first_text(&listed)
            );
            let payload = listed.structured_content.expect("payload");
            assert_eq!(
                payload["id"], expected,
                "{view} on {reference:?} reports the entry, not the frontmatter id"
            );
        }
    }

    teardown(server_handle, client).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// `doc_create` with a destination: the two routes, the boundary refusals
// and the ambiguity report on the wire.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doc_create_path_registers_a_root_file_and_reports_the_route() -> anyhow::Result<()> {
    let root = temp_vault("doc-create-path");
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "raw",
                "title": "Agent guide",
                "path": "AGENTS.md",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    assert_eq!(created_json["route"], "register");
    assert_eq!(created_json["doc_type"], "raw");
    assert_eq!(created_json["id"], "", "a register entry mints no id");
    assert_eq!(
        created_json["path"].as_str().unwrap_or_default(),
        "AGENTS.md"
    );
    assert_eq!(
        fs::read_to_string(root.join("AGENTS.md"))?,
        "# Agent guide\n"
    );
    let config = fs::read_to_string(root.join(".nask/nask.yaml"))?;
    assert!(config.contains("AGENTS.md: raw"), "{config}");

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn doc_create_body_with_a_frontmatter_block_is_refused_on_the_wire() -> anyhow::Result<()> {
    let root = temp_vault("doc-create-body-smuggle");
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    let refused = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "raw",
                "title": "Smuggle",
                "path": "SMUGGLE.md",
                "body": "---\ntitle: \"Smuggled\"\n---\n\n# Body\n",
            }))),
        )
        .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "a body beginning with frontmatter is a second identity"
    );
    let message = first_text(&refused);
    assert!(
        message.contains("frontmatter") && message.contains("title"),
        "the refusal names the block's first key: {message}"
    );
    assert!(!root.join("SMUGGLE.md").exists());
    assert!(
        !fs::read_to_string(root.join(".nask/nask.yaml"))?.contains("SMUGGLE.md"),
        "a refused create writes no register entry"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn doc_create_path_inside_the_docs_tree_reports_the_frontmatter_route() -> anyhow::Result<()>
{
    let root = temp_vault("doc-create-path-docs");
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Plan",
                "path": "docs/guides/PLAN.md",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    assert_eq!(created_json["route"], "frontmatter");
    assert!(
        created_json["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("TEST-")),
        "the frontmatter route mints an id: {created_json:?}"
    );
    let text = fs::read_to_string(root.join("docs/guides/PLAN.md"))?;
    assert!(text.starts_with("---\n"), "{text}");
    let config = fs::read_to_string(root.join(".nask/nask.yaml"))?;
    assert!(!config.contains("managed_paths"), "{config}");

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn doc_create_path_reports_the_ambiguity_it_creates() -> anyhow::Result<()> {
    let root = temp_vault("doc-create-path-collision");
    fs::create_dir_all(root.join("docs/guides"))?;
    fs::write(root.join("docs/guides/AGENTS.md"), "# Guides agents\n")?;
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    let created = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "raw",
                "title": "Agent guide",
                "path": "AGENTS.md",
            }))),
        )
        .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "the ambiguity is reported, never refused: {}",
        first_text(&created)
    );
    let created_json = created.structured_content.expect("structured content");
    let collision = &created_json["collision"];
    assert_eq!(collision["stem"], "AGENTS");
    assert!(
        collision["resolves_citation"].is_null(),
        "no id owns the stem, so the bare name is ambiguous: {collision:?}"
    );
    let candidates = collision["candidates"].as_array().expect("candidate list");
    assert!(
        candidates.iter().any(|candidate| {
            candidate["class"] == "register_key"
                && candidate["reference"] == "AGENTS.md"
                && candidate["escape"] == "./AGENTS.md"
        }),
        "the created entry is in its own candidate set: {candidates:?}"
    );
    assert!(
        candidates.iter().any(|candidate| {
            candidate["class"] == "docs_tree" && candidate["reference"] == "docs/guides/AGENTS.md"
        }),
        "the docs-tree document is a candidate: {candidates:?}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn doc_create_path_refusals_reach_the_wire() -> anyhow::Result<()> {
    let root = temp_vault("doc-create-path-refusals");
    fs::write(root.join("AGENTS.md"), "# Authored\n")?;
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    for (arguments, needle) in [
        (
            json!({"doc_type": "raw", "title": "Agent guide", "path": "AGENTS.md"}),
            "already exists",
        ),
        (
            json!({"doc_type": "raw", "title": "Note", "path": "issues/note.md"}),
            "issues tree",
        ),
        (
            json!({"doc_type": "raw", "title": "Plan", "path": "notes/PLAN"}),
            ".md",
        ),
        (
            json!({"doc_type": "research-note", "title": "Note", "path": "GUIDE.md"}),
            "choose a type without that field",
        ),
    ] {
        let refused = client
            .call_tool(CallToolRequestParams::new("doc_create").with_arguments(args(&arguments)))
            .await?;
        assert!(
            refused.is_error.unwrap_or(false),
            "{arguments} must be refused"
        );
        let message = first_text(&refused);
        assert!(
            message.contains(needle),
            "{arguments} must name the reason ({needle}): {message}"
        );
    }
    assert_eq!(fs::read_to_string(root.join("AGENTS.md"))?, "# Authored\n");
    assert!(!root.join("GUIDE.md").exists());

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn doc_create_path_reports_a_docs_tree_collision_on_the_wire() -> anyhow::Result<()> {
    let root = temp_vault("doc-create-docs-collision");
    let (server_handle, client) = spawn_server(Vault::discover(&root)?).await;

    let first = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Root agents",
                "path": "docs/AGENTS.md",
            }))),
        )
        .await?;
    assert!(!first.is_error.unwrap_or(false), "{}", first_text(&first));
    let first_json = first.structured_content.expect("structured content");
    assert_eq!(first_json["route"], "frontmatter");
    assert_eq!(first_json["key"], "docs/AGENTS.md");

    let second = client
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Guides agents",
                "path": "docs/guides/AGENTS.md",
            }))),
        )
        .await?;
    assert!(
        !second.is_error.unwrap_or(false),
        "the ambiguity is reported, never refused: {}",
        first_text(&second)
    );
    let second_json = second.structured_content.expect("structured content");
    assert_eq!(second_json["key"], "docs/guides/AGENTS.md");
    let collision = &second_json["collision"];
    assert_eq!(collision["stem"], "AGENTS");
    let candidates = collision["candidates"].as_array().expect("candidate list");
    assert!(
        candidates.iter().any(|candidate| {
            candidate["class"] == "docs_tree" && candidate["reference"] == "docs/AGENTS.md"
        }),
        "{candidates:?}"
    );

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

/// `doctor_fix` managed dry-run-vs-fix parity: a fixable stale entry plans
/// its removal and applies it against the same register; a report-only
/// frontmatter conflict leaves an identical residual row in both modes.
#[tokio::test]
async fn doctor_fix_managed_dry_run_and_fix_agree() -> anyhow::Result<()> {
    let root = temp_vault("doctor-fix-managed");
    let vault = Vault::init(&root, "TEST")?;
    let config_path = root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path)?;
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  GONE.md: raw\n");
    fs::write(&config_path, &config)?;
    let (server_handle, client) = spawn_server(vault.clone()).await;

    let dry = client
        .call_tool(
            CallToolRequestParams::new("doctor_fix")
                .with_arguments(args(&json!({"dry_run": true, "only": ["managed"]}))),
        )
        .await?;
    assert!(!dry.is_error.unwrap_or(false), "{}", first_text(&dry));
    let dry = dry.structured_content.expect("dry doctor_fix result");
    assert_eq!(dry["healthy"], true, "{dry}");
    assert!(
        dry["repairs"]
            .as_array()
            .expect("repairs")
            .iter()
            .any(|repair| repair["area"] == "managed"
                && repair["action"]
                    .as_str()
                    .is_some_and(|action| action.starts_with("managed: would remove GONE.md ("))),
        "the dry run plans the removal: {dry}"
    );
    assert_eq!(
        fs::read_to_string(&config_path)?,
        config,
        "the dry run writes no config"
    );

    let fixed = client
        .call_tool(
            CallToolRequestParams::new("doctor_fix")
                .with_arguments(args(&json!({"only": ["managed"]}))),
        )
        .await?;
    assert!(!fixed.is_error.unwrap_or(false), "{}", first_text(&fixed));
    let fixed = fixed.structured_content.expect("doctor_fix result");
    assert_eq!(fixed["healthy"], true, "{fixed}");
    assert!(
        fixed["repairs"]
            .as_array()
            .expect("repairs")
            .iter()
            .any(|repair| repair["area"] == "managed"
                && repair["action"]
                    .as_str()
                    .is_some_and(|action| action.starts_with("managed: removed GONE.md ("))),
        "the fix removes the entry and reports it: {fixed}"
    );
    let after = fs::read_to_string(&config_path)?;
    assert!(!after.contains("managed_paths"), "{after}");

    // Report-only frontmatter conflict: both modes stay unhealthy with the
    // same residual row and no managed repair.
    let guide = "---\ntype: \"raw\"\ntitle: \"Guide\"\n---\n\n# Guide\n";
    fs::write(root.join("GUIDE.md"), guide)?;
    let mut config = fs::read_to_string(&config_path)?;
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  GUIDE.md: raw\n");
    fs::write(&config_path, &config)?;
    let refusal_dry = client
        .call_tool(
            CallToolRequestParams::new("doctor_fix")
                .with_arguments(args(&json!({"dry_run": true, "only": ["managed"]}))),
        )
        .await?;
    assert!(
        !refusal_dry.is_error.unwrap_or(false),
        "{}",
        first_text(&refusal_dry)
    );
    let refusal_dry = refusal_dry.structured_content.expect("dry refusal result");
    assert_eq!(refusal_dry["healthy"], false, "{refusal_dry}");
    assert!(
        refusal_dry.get("repairs").is_none_or(|repairs| repairs
            .as_array()
            .is_some_and(|rows| rows.iter().all(|repair| repair["area"] != "managed"))),
        "no managed repair is planned for a report-only finding: {refusal_dry}"
    );
    let refusal_fix = client
        .call_tool(
            CallToolRequestParams::new("doctor_fix")
                .with_arguments(args(&json!({"only": ["managed"]}))),
        )
        .await?;
    assert!(
        !refusal_fix.is_error.unwrap_or(false),
        "{}",
        first_text(&refusal_fix)
    );
    let refusal_fix = refusal_fix.structured_content.expect("fix refusal result");
    assert_eq!(refusal_fix["healthy"], false, "{refusal_fix}");
    assert!(
        refusal_fix.get("repairs").is_none_or(|repairs| repairs
            .as_array()
            .is_some_and(|rows| rows.iter().all(|repair| repair["area"] != "managed"))),
        "no managed repair runs for a report-only finding: {refusal_fix}"
    );
    let check_detail = |report: &serde_json::Value| -> serde_json::Value {
        report["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .find(|check| check["id"] == "managed")
            .unwrap_or_else(|| panic!("the managed check is reported: {report}"))
            .clone()
    };
    let planned_managed = check_detail(&refusal_dry);
    let fixed_managed = check_detail(&refusal_fix);
    assert_eq!(planned_managed["status"], "finding", "{planned_managed}");
    assert!(
        planned_managed.get("fixable").is_none(),
        "false fixable is omitted: {planned_managed}"
    );
    assert_eq!(fixed_managed["status"], "finding", "{fixed_managed}");
    assert!(
        fixed_managed.get("fixable").is_none(),
        "false fixable is omitted: {fixed_managed}"
    );
    assert_eq!(
        planned_managed["detail"], fixed_managed["detail"],
        "the residual row is identical across modes"
    );
    assert!(
        planned_managed["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("MANAGED-FRONTMATTER"),
        "{planned_managed}"
    );
    assert_eq!(fs::read_to_string(&config_path)?, config);
    assert_eq!(fs::read_to_string(root.join("GUIDE.md"))?, guide);

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn issue_create_rejects_invalid_template_names() -> anyhow::Result<()> {
    let root = temp_vault("issue-template-invalid");
    let outside = nask_core::test_support::scratch_dir(format!(
        "nask-mcp-template-outside-{}",
        std::process::id()
    ));
    fs::write(outside.join("secret.md"), "SECRET-MARKER\n")?;
    let absolute = outside.join("secret");
    let absolute = absolute.to_str().expect("scratch path is UTF-8");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let names = [absolute, "..", ".", "a/b", "a\\b", "C:secret", "a\0b", ""];
    for name in names {
        let created = client
            .call_tool(
                CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                    "title": "X",
                    "template": name
                }))),
            )
            .await?;
        assert!(
            created.is_error.unwrap_or(false),
            "issue_create template {name:?} must fail: {}",
            first_text(&created)
        );
        let message = first_text(&created);
        assert!(
            message.contains("invalid template name"),
            "issue_create template {name:?} must fail with a loud validation error: {message}"
        );
        assert!(
            !message.contains("SECRET-MARKER"),
            "issue_create template {name:?} leaked outside content: {message}"
        );
    }
    fs::create_dir_all(root.join(".nask/templates/issues"))?;
    fs::write(
        root.join(".nask/templates/issues/v1.2.md"),
        "# {{ title }}\n\nDOTTED-ISSUE-BODY\n",
    )?;
    let dotted = client
        .call_tool(
            CallToolRequestParams::new("issue_create").with_arguments(args(&json!({
                "title": "Dotted",
                "template": "v1.2"
            }))),
        )
        .await?;
    assert!(
        !dotted.is_error.unwrap_or(false),
        "dotted template must stay valid: {}",
        first_text(&dotted)
    );
    let dotted_id = dotted.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let vault = Vault::discover(&root)?;
    let issue_path = nask_core::issue::find_issue_path(&vault, &dotted_id)?;
    let body = fs::read_to_string(issue_path)?;
    assert!(body.contains("DOTTED-ISSUE-BODY"), "{body}");
    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    fs::remove_dir_all(&outside).ok();
    Ok(())
}

#[tokio::test]
async fn resource_reads_reject_invalid_template_names() -> anyhow::Result<()> {
    let root = temp_vault("resource-template-invalid");
    let outside = nask_core::test_support::scratch_dir(format!(
        "nask-mcp-resource-outside-{}",
        std::process::id()
    ));
    fs::write(outside.join("secret.md"), "SECRET-MARKER\n")?;
    let absolute = outside.join("secret");
    let absolute = absolute.to_str().expect("scratch path is UTF-8");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;
    let mut uris = Vec::new();
    for side in ["docs", "issues"] {
        uris.extend([
            format!("nask://template/{side}/{absolute}"),
            format!("nask://template/{side}/.."),
            format!("nask://template/{side}/."),
            format!("nask://template/{side}/a/b"),
            format!("nask://template/{side}/a\\b"),
            format!("nask://template/{side}/C:secret"),
            format!("nask://template/{side}/a\0b"),
        ]);
    }
    for uri in &uris {
        let read = client
            .read_resource(ReadResourceRequestParams::new(uri.clone()))
            .await
            .expect_err("resources/read must reject traversal-shaped template names");
        match read {
            ServiceError::McpError(data) => assert!(
                data.message.to_string().contains("unknown resource"),
                "resources/read {uri:?} error must be the unknown-resource error: {}",
                data.message
            ),
            other => panic!("expected McpError for {uri:?}, got {other:?}"),
        }
        let tool = client
            .call_tool(
                CallToolRequestParams::new("resource_get")
                    .with_arguments(args(&json!({ "uri": uri }))),
            )
            .await?;
        assert!(
            tool.is_error.unwrap_or(false),
            "resource_get {uri:?} must fail: {}",
            first_text(&tool)
        );
        let message = first_text(&tool);
        assert!(
            message.contains("unknown resource"),
            "resource_get {uri:?} error must be loud: {message}"
        );
        assert!(
            !message.contains("SECRET-MARKER"),
            "resource_get {uri:?} leaked outside content: {message}"
        );
    }
    fs::create_dir_all(root.join(".nask/templates/docs/v1.2"))?;
    fs::write(
        root.join(".nask/templates/docs/v1.2/v1.2.md"),
        "DOTTED-DOC-RESOURCE\n",
    )?;
    let dotted = client
        .read_resource(ReadResourceRequestParams::new("nask://template/docs/v1.2"))
        .await?;
    let dotted_text = match &dotted.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("expected text resource, got {other:?}"),
    };
    assert!(dotted_text.contains("DOTTED-DOC-RESOURCE"), "{dotted_text}");
    let missing = client
        .read_resource(ReadResourceRequestParams::new(
            "nask://template/issues/v1.2",
        ))
        .await
        .expect_err("issues/v1.2 has no shadow");
    match missing {
        ServiceError::McpError(data) => assert!(
            data.message
                .to_string()
                .contains("unknown issues template: v1.2"),
            "{}",
            data.message
        ),
        other => panic!("expected McpError, got {other:?}"),
    }
    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    fs::remove_dir_all(&outside).ok();
    Ok(())
}

/// Assert that no string inside a tool result carries the vault root path;
/// the vault-root fields themselves (`root`) stay absolute and are checked
/// separately.
fn assert_no_vault_root_in_result(
    value: &serde_json::Value,
    root: &std::path::Path,
    context: &str,
) {
    fn walk(value: &serde_json::Value, root: &str, context: &str, key: Option<&str>) {
        match value {
            serde_json::Value::String(text) => {
                assert!(
                    !text.contains(root),
                    "{context}: result field {key:?} leaks the absolute vault root: {text}"
                );
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    walk(item, root, context, key);
                }
            }
            serde_json::Value::Object(map) => {
                for (child_key, child) in map {
                    walk(child, root, context, Some(child_key.as_str()));
                }
            }
            _ => {}
        }
    }
    let root_text = root.to_string_lossy().replace('\\', "/");
    if let serde_json::Value::Object(map) = value {
        for (key, child) in map {
            if key == "root" {
                assert_eq!(
                    child.as_str(),
                    Some(root_text.as_str()),
                    "{context}: the root field stays absolute"
                );
            } else {
                walk(child, &root_text, context, Some(key.as_str()));
            }
        }
    } else {
        walk(value, &root_text, context, None);
    }
}

async fn call_tool_ok(
    client: &Client,
    tool: &str,
    arguments: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args(&arguments)))
        .await?;
    anyhow::ensure!(
        !result.is_error.unwrap_or(false),
        "{tool} failed: {}",
        first_text(&result)
    );
    result
        .structured_content
        .ok_or_else(|| anyhow::anyhow!("{tool} returned no structured content"))
}

#[tokio::test]
async fn result_target_paths_are_vault_relative_across_the_surface() -> anyhow::Result<()> {
    let root = temp_vault("vault-relative-paths");
    let vault = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault).await;

    // Docs used by the read/list/rename/import/move/delete surfaces.
    let created = call_tool_ok(
        &client,
        "doc_create",
        json!({"doc_type": "doc", "title": "Sample", "path": "docs/sample.md"}),
    )
    .await?;
    assert_no_vault_root_in_result(&created, &root, "doc_create");
    assert_eq!(created["path"], "docs/sample.md");
    call_tool_ok(
        &client,
        "doc_create",
        json!({"doc_type": "doc", "title": "Rename me", "path": "docs/rename-me.md"}),
    )
    .await?;
    call_tool_ok(
        &client,
        "doc_create",
        json!({"doc_type": "research-note", "title": "Move me", "category": "projects"}),
    )
    .await?;
    call_tool_ok(
        &client,
        "doc_create",
        json!({"doc_type": "doc", "title": "Delete me", "path": "docs/delete-me.md"}),
    )
    .await?;
    fs::write(
        root.join("docs/foreign.md"),
        "# Foreign\n\nPlain markdown.\n",
    )?;
    fs::write(
        root.join("docs/unimported.md"),
        "# Unimported\n\nNo frontmatter.\n",
    )?;
    fs::write(
        root.join("docs/broken.md"),
        "---\nid: [unterminated\n---\n\n# Broken\n",
    )?;

    // Read views: full, map, slice, meta, integrity, and the unchanged stub.
    let full = call_tool_ok(
        &client,
        "read",
        json!({"target": "docs/sample.md", "view": "full"}),
    )
    .await?;
    assert_no_vault_root_in_result(&full, &root, "read full");
    assert_eq!(full["path"], "docs/sample.md");
    let map = call_tool_ok(
        &client,
        "read",
        json!({"target": "docs/sample.md", "view": "map"}),
    )
    .await?;
    assert_no_vault_root_in_result(&map, &root, "read map");
    assert_eq!(map["path"], "docs/sample.md");
    let slice = call_tool_ok(
        &client,
        "read",
        json!({"target": "docs/sample.md", "view": "slice", "range": [1, 3]}),
    )
    .await?;
    assert_no_vault_root_in_result(&slice, &root, "read slice");
    assert_eq!(slice["path"], "docs/sample.md");
    let meta = call_tool_ok(
        &client,
        "read",
        json!({"target": "docs/sample.md", "view": "meta"}),
    )
    .await?;
    assert_no_vault_root_in_result(&meta, &root, "read meta");
    assert_eq!(meta["path"], "docs/sample.md");
    let integrity = call_tool_ok(
        &client,
        "read",
        json!({"target": "docs/sample.md", "view": "integrity"}),
    )
    .await?;
    assert_no_vault_root_in_result(&integrity, &root, "read integrity");
    assert_eq!(integrity["path"], "docs/sample.md");
    let unchanged = call_tool_ok(
        &client,
        "read",
        json!({"target": "docs/sample.md", "view": "full"}),
    )
    .await?;
    assert_no_vault_root_in_result(&unchanged, &root, "read file_unchanged");
    assert_eq!(unchanged["view"], "file_unchanged");
    assert_eq!(unchanged["path"], "docs/sample.md");

    // List rows: doc summary, unimported, and per-file errors.
    let listed = call_tool_ok(&client, "list", json!({"kind": "doc", "limit": 20})).await?;
    assert_no_vault_root_in_result(&listed, &root, "list docs");
    assert!(
        listed["docs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|doc| doc["path"]
                .as_str()
                .is_some_and(|path| !path.starts_with('/'))),
        "doc summaries are vault-relative: {listed}"
    );
    let unimported_paths: Vec<&str> = listed["unimported"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(
        unimported_paths.contains(&"docs/unimported.md")
            && unimported_paths.contains(&"docs/foreign.md"),
        "unimported paths are vault-relative: {listed}"
    );
    assert_eq!(listed["errors"][0]["path"], "docs/broken.md");

    // Import: path and relocated_from are vault-relative; re-importing an
    // already-doc file reports its placement base vault-relative.
    let imported =
        call_tool_ok(&client, "doc_import", json!({"paths": ["docs/foreign.md"]})).await?;
    assert_no_vault_root_in_result(&imported, &root, "doc_import");
    assert_eq!(imported["files"][0]["path"], "docs/knowledge/foreign.md");
    assert_eq!(imported["files"][0]["relocated_from"], "docs/foreign.md");
    let reimported = call_tool_ok(
        &client,
        "doc_import",
        json!({"paths": ["docs/knowledge/foreign.md"]}),
    )
    .await?;
    assert_no_vault_root_in_result(&reimported, &root, "doc_import already_doc");
    assert_eq!(reimported["files"][0]["expected_base"], "docs/knowledge");

    // Rename result.
    let rename_version = mcp_doc_version(&client, "docs/rename-me.md").await;
    let renamed = call_tool_ok(
        &client,
        "doc_rename",
        json!({
            "id": "docs/rename-me.md",
            "new_stem": "renamed-me",
            "expect_version": rename_version,
        }),
    )
    .await?;
    assert_no_vault_root_in_result(&renamed, &root, "doc_rename");
    assert_eq!(renamed["from"], "docs/rename-me.md");
    assert_eq!(renamed["to"], "docs/knowledge/renamed-me.md");

    // Category move: element report paths and details.
    let move_version = mcp_doc_version(&client, "docs/research/projects/move-me.md").await;
    let moved = call_tool_ok(
        &client,
        "edit",
        json!({
            "target": "docs/research/projects/move-me.md",
            "expect_version": move_version,
            "operations": [{"op": "category_set", "category": "tooling"}],
        }),
    )
    .await?;
    assert_no_vault_root_in_result(&moved, &root, "edit category_set");
    assert_eq!(
        moved["elements"][0]["from"],
        "docs/research/projects/move-me.md"
    );
    assert_eq!(
        moved["elements"][0]["to"],
        "docs/research/tooling/move-me.md"
    );

    // Reindex skipped paths.
    let reindexed = call_tool_ok(&client, "reindex", json!({})).await?;
    assert_no_vault_root_in_result(&reindexed, &root, "reindex");
    assert_eq!(reindexed["skipped"][0], "docs/broken.md");

    // Archive hydrate path.
    let issue = call_tool_ok(
        &client,
        "issue_create",
        json!({"title": "Archived path issue", "body": "Body."}),
    )
    .await?;
    let issue_id = issue["id"].as_str().expect("issue id").to_string();
    let version = mcp_issue_version(&client, &issue_id).await;
    call_tool_ok(
        &client,
        "issue_update",
        json!({"id": issue_id, "status": "in_progress", "expect_version": version}),
    )
    .await?;
    let version = mcp_issue_version(&client, &issue_id).await;
    call_tool_ok(
        &client,
        "issue_update",
        json!({"id": issue_id, "status": "closed", "expect_version": version}),
    )
    .await?;
    let archived = call_tool_ok(&client, "issue_archive", json!({"ids": [issue_id]})).await?;
    assert_no_vault_root_in_result(&archived, &root, "issue_archive");
    let hydrated = call_tool_ok(&client, "archive_hydrate", json!({"ids": [issue_id]})).await?;
    assert_no_vault_root_in_result(&hydrated, &root, "archive_hydrate");
    assert_eq!(
        hydrated["hydrated"][0]["path"],
        format!("issues/closed/{issue_id}-archived-path-issue.md")
    );

    // Delete and restore locations.
    let delete_version = mcp_doc_version(&client, "docs/delete-me.md").await;
    let deleted = call_tool_ok(
        &client,
        "delete",
        json!({"target": "docs/delete-me.md", "expect_version": delete_version}),
    )
    .await?;
    assert_no_vault_root_in_result(&deleted, &root, "delete");
    assert_eq!(deleted["location"], "docs/.trash/delete-me.md");
    let restored = call_tool_ok(&client, "restore", json!({"target": "delete-me"})).await?;
    assert_no_vault_root_in_result(&restored, &root, "restore");
    assert_eq!(restored["location"], "docs/delete-me.md");

    // Config infra paths are vault-relative; the vault-root field stays absolute.
    let config_list = call_tool_ok(&client, "config", json!({"action": "list"})).await?;
    assert_no_vault_root_in_result(&config_list, &root, "config list");
    assert_eq!(config_list["file"], ".nask/nask.yaml");
    let config_where = call_tool_ok(&client, "config", json!({"action": "where"})).await?;
    assert_no_vault_root_in_result(&config_where, &root, "config where");
    assert_eq!(config_where["file"], ".nask/nask.yaml");
    let config_check = call_tool_ok(&client, "config", json!({"action": "check"})).await?;
    assert_no_vault_root_in_result(&config_check, &root, "config check");
    assert_eq!(config_check["file"], ".nask/nask.yaml");
    let config_version = config_list["version"].as_str().expect("config version");
    let config_set = call_tool_ok(
        &client,
        "config_set",
        json!({"key": "index.auto", "value": "false", "expect_version": config_version}),
    )
    .await?;
    assert_no_vault_root_in_result(&config_set, &root, "config_set");
    assert_eq!(config_set["path"], ".nask/nask.yaml");

    // Vault info: the root stays absolute and nothing else leaks it.
    let info = call_tool_ok(&client, "vault_info", json!({})).await?;
    assert_no_vault_root_in_result(&info, &root, "vault_info");

    teardown(server_handle, client).await;
    fs::remove_dir_all(&root).ok();
    Ok(())
}
