// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Regression tests: single-flight index rebuild under
//! concurrent/pipelined searches.
//!
//! The repro: a write invalidates the index
//! fingerprint, then pipelined `search` calls (the way MCP clients issue
//! parallel tool calls in one session) all enter `index::build`
//! concurrently and race tantivy's directory lock — callers lose with
//! raw engine noise ("Failed to acquire Lockfile: `LockBusy`", ".tmp"
//! deletions, "An index writer was killed", "FileDoesNotExist(meta.json)").
//!
//! These tests are DETERMINISTIC CONTENTION, never sleep-based: the
//! fan-outs fire N concurrent calls into the real rmcp dispatch path
//! (one session, parallel tool calls) and assert the invariants — all
//! Ok, no engine noise on the wire, exactly one completed rebuild,
//! monotone catch-up. Each call is timeout-hardened with the
//! `bounded_call` pattern (a stranded request fails named in 30 s
//! instead of hanging the suite — the suite-killer class).
//!
//! Rebuild observability rides `nask_core::index::INDEX_BUILD_COUNTS`
//! (a `#[doc(hidden)]` test counter): the single-flight invariant
//! "N concurrent stale-path searches → exactly ONE build" is read off
//! it, never guessed from timing.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::time::Duration;

use nask_core::vault::Vault;
use nask_mcp::NaskServer;
use rmcp::{
    ClientHandler, RoleClient,
    model::{CallToolRequestParams, ContentBlock},
    service::{Peer, ServiceExt},
};
use serde_json::json;

/// The pipelining client handle: the `RunningService` Derefs to this
/// `Peer`, which is `Clone` — every fan-out task carries its own peer;
/// requests share the ONE session (the exact pipelined-calls shape the
/// fresh-eyes repro exercised).
type Client = rmcp::service::RunningService<RoleClient, TestClient>;

#[derive(Debug, Default, Clone)]
struct TestClient;

impl ClientHandler for TestClient {}

/// Convert a `json!` object literal into the `JsonObject` argument map
/// `CallToolRequestParams::with_arguments` expects.
fn args(value: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().expect("arguments object").clone()
}

/// A fresh temp vault for the contention tests.
fn temp_vault(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-concurrent-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    Vault::init(&dir, "TEST").expect("vault init");
    dir
}

/// Spawn the server over an in-memory duplex pair and connect a test
/// client — the same `serve()` path the stdio server uses.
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
        .map(|text| text.text.clone())
        .unwrap_or_default()
}

/// Hard ceiling on one tool call (the `bounded_call` pattern): a
/// regression that strands a pending request
/// — a killed server task, a lost response frame — must fail named in
/// 30 s, never hang the suite.
async fn bounded_call(
    phase: &str,
    peer: &rmcp::service::Peer<RoleClient>,
    params: CallToolRequestParams,
) -> anyhow::Result<rmcp::model::CallToolResult> {
    tokio::time::timeout(Duration::from_secs(30), peer.call_tool(params))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "timed out after 30s in {phase}: the pending tool call never resolved \
                 (a stranded request, not a slow one)"
            )
        })?
        .map_err(|error| anyhow::anyhow!("tool call errored in {phase}: {error}"))
}

/// Create one doc through the MCP `doc_create` tool (the official
/// write path — template-rendered markdown under `docs/`).
async fn create_doc(
    phase: &str,
    peer: &rmcp::service::Peer<RoleClient>,
    title: &str,
    body: &str,
) -> anyhow::Result<String> {
    let created = bounded_call(
        phase,
        peer,
        CallToolRequestParams::new("doc_create").with_arguments(args(
            &json!({"doc_type": "doc", "title": title, "body": body}),
        )),
    )
    .await?;
    assert!(
        !created.is_error.unwrap_or(false),
        "{phase} failed: {}",
        first_text(&created)
    );
    Ok(created.structured_content.expect("created")["id"]
        .as_str()
        .expect("doc id")
        .to_string())
}

/// Fire `degree` pipelined `search` calls and await them all. Every
/// call must succeed with structured hits and NOTHING that smells like
/// raw tantivy engine noise on the wire — the agent-readable ONE
/// envelope is the only allowed failure channel, and these calls are
/// not allowed to fail at all.
async fn search_fan_out(peer: &rmcp::service::Peer<RoleClient>, query: &str, degree: usize) {
    let mut handles = Vec::with_capacity(degree);
    for index in 0..degree {
        let phase = format!("search-fan-out/{query}/{index}");
        let peer = peer.clone();
        let params = CallToolRequestParams::new("search")
            .with_arguments(args(&json!({"query": query, "limit": 20, "scope": "all"})));
        handles.push(tokio::spawn(async move {
            bounded_call(&phase, &peer, params).await
        }));
    }
    for handle in handles {
        let result = handle
            .await
            .expect("fan-out task must join")
            .expect("bounded call must resolve");
        let phase = "search-fan-out";
        assert!(
            !result.is_error.unwrap_or(false),
            "{phase} must succeed; got error result: {}",
            first_text(&result)
        );
        let text = first_text(&result);
        for banned in [
            "tantivy",
            "LockBusy",
            "Lockfile",
            "writer was killed",
            "FileDoesNotExist",
        ] {
            assert!(
                !text.contains(banned),
                "{phase} leaked raw engine noise ({banned}) to the wire: {text}"
            );
        }
        let structured = result
            .structured_content
            .clone()
            .expect("search is structured");
        assert!(
            structured["hits"].is_array(),
            "{phase} must return the hits array: {structured}"
        );
    }
}

/// A (fresh-eyes repro): make any write, then fire 10 pipelined
/// searches. WITHOUT single-flight the stale path rebuilds
/// concurrently and the fan-out loses with raw tantivy errors; WITH
/// it, exactly ONE rebuild runs, every caller waits for it or
/// re-checks and skips, and all searches succeed against the fresh
/// index.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fan_out_after_write_runs_exactly_one_rebuild_and_all_searches_succeed()
-> anyhow::Result<()> {
    let root = temp_vault("fanout-after-write");
    let vault_handle = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault_handle.clone()).await;

    // The fingerprint invalidator: one write (cold vault — no index has
    // ever been built, so the stale path is deterministic for ALL
    // callers).
    create_doc(
        "fan_out_after_write/create-doc",
        &client,
        "Zebra Quarantine",
        "# Zebra Quarantine\n\nquarantine the zebras before transport\n",
    )
    .await?;

    // Per-vault build count (observability): the delta over
    // THIS vault is exact even with the sibling tests building theirs
    // in parallel.
    let before = nask_core::index::index_build_count(&vault_handle);
    search_fan_out(&client, "zebra", 10).await;
    assert_eq!(
        nask_core::index::index_build_count(&vault_handle) - before,
        1,
        "exactly ONE rebuild for the whole fan-out"
    );

    // The single rebuild recorded a fresh snapshot — no residue.
    assert!(
        !nask_core::index::needs_rebuild(&vault_handle),
        "the rebuild must have left the index fresh"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// B (cold-start fan-out): the repro's second shape — first-ever
/// searches on a fresh vault, 10 pipelined ("only the last succeeded"
/// without the fix). All 10 succeed; one rebuild serves them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_start_fan_out_builds_once_and_all_searches_succeed() -> anyhow::Result<()> {
    let root = temp_vault("fanout-cold-start");
    let vault_handle = Vault::init(&root, "TEST")?;
    let (server_handle, client) = spawn_server(vault_handle.clone()).await;
    create_doc(
        "cold_start_fan_out/create-doc",
        &client,
        "Antelope Ledger",
        "# Antelope Ledger\n\ntag the antelopes at dawn\n",
    )
    .await?;

    let before = nask_core::index::index_build_count(&vault_handle);
    search_fan_out(&client, "antelope", 10).await;
    assert_eq!(
        nask_core::index::index_build_count(&vault_handle) - before,
        1,
        "cold-start fan-out: one rebuild"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// C (search-during-write coherence): a write landing while a
/// search-driven rebuild runs must never corrupt anything. Contract
/// (documented on `refresh_index_for_search`): the in-flight searches
/// serve a consistent point-in-time view, all succeed, and the NEXT
/// search catches up to the late write — monotone catch-up, no lost
/// updates (search is read-only).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_during_write_serves_point_in_time_then_catches_up() -> anyhow::Result<()> {
    let root = temp_vault("search-during-write");
    let (server_handle, client) = spawn_server(Vault::init(&root, "TEST")?).await;

    // Doc 1 exists before the fan-out: the in-flight searches' guaranteed
    // point-in-time content (its single rebuild may or may not include
    // doc 2 depending on where that write lands — every ordering must
    // end Ok).
    create_doc(
        "search_during_write/create-doc-1",
        &client,
        "Zebra Roster",
        "# Zebra Roster\n\nzebras muster at dusk\n",
    )
    .await?;

    // Launch the search fan-out (cold vault → stale path → the single
    // rebuild), then IMMEDIATELY fire the mid-flight write. No sleeps:
    // the assertions below hold under ANY interleaving of the rebuild
    // and the write. The fan-out task carries its own `Peer` clone —
    // `RunningService` is not `Clone`, but Deref-to-`Peer` is.
    let fanout_peer = Peer::clone(&client);
    let fanout = tokio::spawn(async move { search_fan_out(&fanout_peer, "muster", 10).await });
    let late_write = create_doc(
        "search_during_write/create-doc-2",
        &client,
        "Yak Registrar",
        "# Yak Registrar\n\nyaks register at night\n",
    )
    .await;
    assert!(late_write.is_ok(), "the mid-flight write must succeed");
    fanout.await.expect("fan-out task must join");

    // Catch-up: the next search finds BOTH the late write and the
    // earlier document — monotone, no lost updates.
    search_fan_out_peek(&client, "night", "Yak Registrar").await?;
    search_fan_out_peek(&client, "dusk", "Zebra Roster").await?;

    teardown(server_handle, client).await;
    Ok(())
}

/// One-connection search asserting that `expected_title` is among the
/// hits (the catch-up probe of test C).
async fn search_fan_out_peek(
    peer: &rmcp::service::Peer<RoleClient>,
    query: &str,
    expected_title: &str,
) -> anyhow::Result<()> {
    let result = bounded_call(
        "search-peek",
        peer,
        CallToolRequestParams::new("search")
            .with_arguments(args(&json!({"query": query, "limit": 20, "scope": "all"}))),
    )
    .await?;
    assert!(
        !result.is_error.unwrap_or(false),
        "search peek must succeed: {}",
        first_text(&result)
    );
    let structured = result.structured_content.expect("search is structured");
    let found = structured["hits"]
        .as_array()
        .expect("hits array")
        .iter()
        .any(|hit| hit["title"].as_str() == Some(expected_title));
    assert!(
        found,
        "`{query}` must hit `{expected_title}` after catch-up: {structured}"
    );
    Ok(())
}
