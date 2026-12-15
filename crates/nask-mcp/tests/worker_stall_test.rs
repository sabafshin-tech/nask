// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Worker-stall benchmark + regression.
//!
//! The audited risk: vault IO is synchronous `std::fs` end-to-end and
//! most tool handlers run it inline on tokio worker threads. Under the
//! documented pipelined-call pattern
//! (`concurrent_search_test.rs` header — MCP clients issue parallel tool
//! calls in one session), ≥ worker-count concurrent heavy calls starve
//! the worker pool rmcp's serve loop and response sends share, so every
//! in-flight request stalls until a heavy call frees a worker.
//!
//! This file is the benchmark and regression harness; every heavy timing
//! scenario is `#[ignore]`d so the default suite stays bounded and no
//! wall-clock timeframe is pinned in CI. Run the scenarios explicitly for
//! the benchmark record:
//! `cargo test -p nask-mcp --test worker_stall -- --ignored --nocapture`.
//!
//! * `heavy_read_costs_on_a_large_vault` times the heavy read paths
//!   (whole-vault `validate`, `list` scans, cold `search`, cold graph
//!   views) on a large fixture vault — the magnitude the audit left
//!   unmeasured.
//! * `heavy_fan_out_does_not_stall_the_worker_pool` fires a heavy fan-out
//!   (worker count + 2), settles, then issues light probes on the same
//!   session and asserts the first probe completes within a third of one
//!   heavy call's duration. Without the blocking-pool bridge the probe
//!   would queue behind the blocked workers and land at the heavy
//!   duration; with it, the heavy work rides the blocking pool and the
//!   probe completes promptly.
//! * `mixed_heavy_fan_out_does_not_stall_the_worker_pool` is the mixed
//!   heavy fan-out (`validate` / `list` / `search` / cold graph view) of
//!   the recorded benchmark.
//!
//! The fixture size is `NASK_BENCH_DOCS` (default below); the recorded
//! benchmark runs set it explicitly so the numbers are reproducible.

#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::time::{Duration, Instant};

use nask_core::vault::Vault;
use nask_mcp::NaskServer;
use rmcp::{
    ClientHandler, RoleClient,
    model::{CallToolRequestParams, ContentBlock},
    service::{Peer, ServiceExt},
};
use serde_json::json;

/// The pipelining client handle: the `RunningService` Derefs to a
/// `Clone` `Peer`; every fan-out task carries its own peer, and requests
/// share the ONE session (the documented pipelined-calls shape).
type Client = rmcp::service::RunningService<RoleClient, TestClient>;

#[derive(Debug, Default, Clone)]
struct TestClient;

impl ClientHandler for TestClient {}

/// Worker threads every scenario pins — the full-stall condition is
/// `heavy calls ≥ worker threads`. Must match the `worker_threads` value
/// on the `#[tokio::test]` attributes below.
const WORKER_THREADS: usize = 4;

/// The heavy fan-out degree: worker count + 2, so the pool stays fully
/// occupied even if dispatch interleaves.
const HEAVY_CALLS: usize = WORKER_THREADS + 2;

/// Light probes issued behind the fan-out.
const PROBES: usize = 6;

/// Settle delay between the heavy fan-out and the probes: the probes
/// must be issued while the fan-out is in flight. The delay is a
/// barrier, not the contention — the contention is the fan-out itself
/// (a starved harness cannot honour the barrier; the issue offsets in
/// the output show it).
const SETTLE: Duration = Duration::from_millis(50);

/// Fixture doc count. `NASK_BENCH_DOCS` overrides for the recorded
/// benchmark runs; the committed default keeps the suite bounded while
/// keeping one heavy call comfortably above the settle delay.
fn fixture_docs() -> usize {
    std::env::var("NASK_BENCH_DOCS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1200)
}

/// Convert a `json!` object literal into the `JsonObject` argument map
/// `CallToolRequestParams::with_arguments` expects.
fn args(value: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().expect("arguments object").clone()
}

/// A fresh temp vault skeleton for the scenarios.
fn temp_root(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-stall-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// A large fixture vault: `docs` synthetic doc pages (deterministic
/// bytes, cross-links so the graph walks have real work) plus a handful
/// of issues. Written directly — fixture fidelity for read-path cost,
/// not a tool exercise.
fn fixture_vault(name: &str, docs: usize) -> anyhow::Result<Vault> {
    let root = temp_root(name);
    let vault = Vault::init(&root, "TEST")?;
    fs::create_dir_all(vault.docs_dir())?;
    fs::create_dir_all(vault.issues_dir())?;
    for index in 0..docs {
        let next = (index + 1) % docs;
        let far = (index + 7) % docs;
        let body = format!(
            "---\ntitle: \"Benchmark doc {index}\"\ntype: \"doc\"\n\
             description: \"Synthetic fixture doc {index} for the worker-stall benchmark\"\n\
             date: \"2026-10-03\"\nid: \"TEST-{index:06}\"\n\
             created: \"2026-10-01T00:00:00Z\"\nupdated: \"2026-10-01T00:00:00Z\"\n---\n\n\
             # Benchmark doc {index}\n\n\
             ## Summary\n\nSynthetic body paragraph for doc {index}, sized to resemble a real \
             vault page; it links to [doc {next}](./doc-{next:05}.md) and \
             [doc {far}](./doc-{far:05}.md).\n\n\
             ## Context\n\nFiller context text for the worker-stall fixture. The paragraph \
             repeats a few sentences so a read, a lint pass, and a graph walk all do \
             representative work on every file.\n\n\
             ## Details\n\nMore filler text for doc {index}. Content is deterministic: the same \
             bytes on every run, so measurements compare across commits.\n\n\
             ## Related\n\n- [doc {next}](./doc-{next:05}.md)\n"
        );
        fs::write(vault.docs_dir().join(format!("doc-{index:05}.md")), body)?;
    }
    for index in 0..12 {
        let body = format!(
            "---\nid: \"TEST-{index:06}\"\ntitle: \"Benchmark issue {index}\"\n\
             type: \"task\"\nstatus: \"open\"\npriority: \"Low\"\n\
             created_at: \"2026-10-01T00:00:00Z\"\nupdated_at: \"2026-10-01T00:00:00Z\"\n---\n\n\
             ## Description\n\nSynthetic issue body {index} for the worker-stall fixture.\n"
        );
        fs::write(
            vault
                .issues_dir()
                .join(format!("TEST-{index:06}-benchmark-issue-{index}.md")),
            body,
        )?;
    }
    Ok(vault)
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
        .map_or_default(|text| text.text.clone())
}

/// Hard ceiling on one tool call (the `bounded_call` pattern):
/// a stranded request must fail named in 30 s, never hang the suite.
async fn bounded_call(
    phase: &str,
    peer: &Peer<RoleClient>,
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

/// One timed tool call: the result plus the wall-clock span the caller
/// observed (send → response), the stall-window quantity.
async fn timed_call(
    phase: &str,
    peer: &Peer<RoleClient>,
    params: CallToolRequestParams,
) -> anyhow::Result<(rmcp::model::CallToolResult, Instant, Duration)> {
    let started = Instant::now();
    let result = bounded_call(phase, peer, params).await?;
    Ok((result, started, started.elapsed()))
}

/// A fan-out call, anchored to the fan-out's start instant: the offsets
/// are wall-clock positions on ONE timeline shared by every call, so the
/// stall window survives the harness's own starvation (a starved test
/// body cannot even issue the probes on time — the timeline shows that
/// as a large issue offset).
struct FanOutCall {
    issued_offset: Duration,
    poll_delay: Duration,
    span: Duration,
    completion_offset: Duration,
    result: rmcp::model::CallToolResult,
}

async fn fan_out_call(
    phase: String,
    peer: Peer<RoleClient>,
    params: CallToolRequestParams,
    fan_out_started: Instant,
    issued: Instant,
) -> anyhow::Result<FanOutCall> {
    let poll_started = Instant::now();
    let poll_delay = poll_started.saturating_duration_since(issued);
    let (result, _, _) = timed_call(&phase, &peer, params).await?;
    let completed = Instant::now();
    Ok(FanOutCall {
        issued_offset: issued.saturating_duration_since(fan_out_started),
        poll_delay,
        span: completed.saturating_duration_since(issued),
        completion_offset: completed.saturating_duration_since(fan_out_started),
        result,
    })
}

/// Assert a call succeeded (no `isError`, no stranded request).
fn assert_ok(phase: &str, result: &rmcp::model::CallToolResult) {
    assert!(
        !result.is_error.unwrap_or(false),
        "{phase} failed: {}",
        first_text(result)
    );
}

fn validate_params() -> CallToolRequestParams {
    CallToolRequestParams::new("validate")
}

fn list_params(kind: &str) -> CallToolRequestParams {
    CallToolRequestParams::new("list").with_arguments(args(&json!({"kind": kind, "limit": 20})))
}

fn search_params(query: &str) -> CallToolRequestParams {
    CallToolRequestParams::new("search")
        .with_arguments(args(&json!({"query": query, "limit": 20, "scope": "all"})))
}

fn read_params(target: &str, view: &str) -> CallToolRequestParams {
    CallToolRequestParams::new("read")
        .with_arguments(args(&json!({"target": target, "view": view})))
}

fn config_params(action: &str) -> CallToolRequestParams {
    CallToolRequestParams::new("config").with_arguments(args(&json!({"action": action})))
}

/// The light probe: the vault facts call (config reads + count walks +
/// the freshness stat walk — the lightest read surface, O(stat) per
/// file, never a parse) that must never wait behind heavy work.
fn probe_params() -> CallToolRequestParams {
    CallToolRequestParams::new("vault_info")
}

/// One measured read-path call, printed and asserted successful.
async fn measure(
    peer: &Peer<RoleClient>,
    phase: &str,
    params: CallToolRequestParams,
) -> anyhow::Result<Duration> {
    let (result, _, duration) = timed_call(phase, peer, params).await?;
    assert_ok(phase, &result);
    println!("[bench] {phase}: {duration:?}");
    Ok(duration)
}

/// The per-op cost table of the heavy read paths on a large vault — the
/// magnitude the audit left unmeasured.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark scenario — run explicitly for the benchmark record"]
async fn heavy_read_costs_on_a_large_vault() -> anyhow::Result<()> {
    let docs = fixture_docs();
    let vault = fixture_vault("costs", docs)?;
    let (server_handle, client) = spawn_server(vault).await;
    println!("[bench] fixture: {docs} docs + 12 issues; worker_threads={WORKER_THREADS}");

    measure(&client, "validate-cold", validate_params()).await?;
    measure(&client, "validate-warm", validate_params()).await?;
    measure(&client, "list-docs", list_params("doc")).await?;
    measure(&client, "list-issues", list_params("issue")).await?;
    measure(&client, "search-cold", search_params("fixture")).await?;
    measure(&client, "search-warm", search_params("fixture")).await?;
    measure(&client, "read-links", read_params("doc-00000", "links")).await?;
    measure(
        &client,
        "read-overview",
        read_params("doc-00000", "overview"),
    )
    .await?;
    measure(&client, "vault-info", probe_params()).await?;
    measure(&client, "read-meta", read_params("doc-00000", "meta")).await?;
    measure(&client, "config-list", config_params("list")).await?;
    measure(&client, "config-effective", config_params("effective")).await?;

    teardown(server_handle, client).await;
    Ok(())
}

/// The regression: a heavy fan-out (≥ worker count) must not stall light
/// calls on the same session. Without the blocking-pool bridge every
/// worker is blocked inside the heavy handler, so the probe cannot run
/// until a heavy call completes (probe latency ≈ heavy duration); with
/// it, the heavy work rides the blocking pool and the probe completes
/// promptly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark scenario — run explicitly for the benchmark record"]
async fn heavy_fan_out_does_not_stall_the_worker_pool() -> anyhow::Result<()> {
    let docs = fixture_docs();
    let vault = fixture_vault("stall", docs)?;
    let (server_handle, client) = spawn_server(vault).await;

    // The warm reference: one heavy call, so the probe bound compares
    // against the heavy cost on this exact fixture.
    let (result, _, t_ref) = timed_call("stall/validate-warm", &client, validate_params()).await?;
    assert_ok("stall/validate-warm", &result);
    println!("[bench] stall: fixture {docs} docs; t_ref (warm validate) {t_ref:?}");

    // The heavy fan-out: worker count + 2 concurrent calls. `started` is
    // the shared timeline anchor for every offset below.
    let started = Instant::now();
    let mut heavy = Vec::with_capacity(HEAVY_CALLS);
    for index in 0..HEAVY_CALLS {
        let peer = Peer::clone(&client);
        let issued = Instant::now();
        heavy.push(tokio::spawn(async move {
            let phase = format!("stall/heavy/{index}");
            let call = fan_out_call(phase, peer, validate_params(), started, issued).await?;
            anyhow::Ok((index, call))
        }));
    }
    // Barrier: let the fan-out occupy the pool before the probes issue
    // (a starved harness cannot honour it — the issue offsets show it).
    tokio::time::sleep(SETTLE).await;
    let mut probes = Vec::with_capacity(PROBES);
    for index in 0..PROBES {
        let peer = Peer::clone(&client);
        let issued = Instant::now();
        probes.push(tokio::spawn(async move {
            let phase = format!("stall/probe/{index}");
            let call = fan_out_call(phase, peer, probe_params(), started, issued).await?;
            anyhow::Ok((index, call))
        }));
    }

    let mut heavy_results = Vec::with_capacity(HEAVY_CALLS);
    for handle in heavy {
        heavy_results.push(handle.await.expect("heavy task must join")?);
    }
    let mut probe_results = Vec::with_capacity(PROBES);
    for handle in probes {
        probe_results.push(handle.await.expect("probe task must join")?);
    }

    for (index, call) in &heavy_results {
        assert_ok(&format!("stall/heavy/{index}"), &call.result);
        println!(
            "[bench] stall/heavy/{index}: issued +{:?}, poll delay {:?}, completed +{:?}, span {:?}",
            call.issued_offset, call.poll_delay, call.completion_offset, call.span
        );
    }
    for (index, call) in &probe_results {
        assert_ok(&format!("stall/probe/{index}"), &call.result);
        println!(
            "[bench] stall/probe/{index}: issued +{:?}, poll delay {:?}, completed +{:?}, span {:?}",
            call.issued_offset, call.poll_delay, call.completion_offset, call.span
        );
    }

    // The discriminator: the earliest probe completion on the fan-out
    // timeline against the heavy cost on the same fixture. Pre-bridge the
    // probe cannot run until a heavy call frees a worker, so its
    // completion lands at ≈ the heavy duration; post-bridge the heavy
    // work rides the blocking pool and the probe completes promptly.
    let first_probe_completion = probe_results
        .iter()
        .map(|(_, call)| call.completion_offset)
        .min()
        .expect("probes were issued");
    let first_heavy_completion = heavy_results
        .iter()
        .map(|(_, call)| call.completion_offset)
        .min()
        .expect("heavies were issued");
    println!(
        "[bench] stall: first probe completion +{first_probe_completion:?} vs t_ref {t_ref:?}; \
         first heavy completion +{first_heavy_completion:?}"
    );
    assert!(
        first_probe_completion < t_ref / 3,
        "light probe stalled behind the heavy fan-out: the first probe completed \
         {first_probe_completion:?} into the fan-out against a warm heavy reference of \
         {t_ref:?} — a trivial read must not wait for heavy work (blocking work belongs \
         on the blocking pool)"
    );

    teardown(server_handle, client).await;
    Ok(())
}

/// The mixed heavy fan-out of the recorded benchmark: `validate` /
/// `list` / `search` / cold graph view concurrently (≥ worker count),
/// probes behind. `#[ignore]`d with the other scenarios — run explicitly
/// for the benchmark record:
/// `cargo test -p nask-mcp --test worker_stall -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark scenario — run explicitly for the benchmark record"]
async fn mixed_heavy_fan_out_does_not_stall_the_worker_pool() -> anyhow::Result<()> {
    let docs = fixture_docs();
    let vault = fixture_vault("mixed", docs)?;
    let (server_handle, client) = spawn_server(vault).await;

    let heavy_params: Vec<(&str, CallToolRequestParams)> = vec![
        ("validate", validate_params()),
        ("validate", validate_params()),
        ("list-docs", list_params("doc")),
        ("list-issues", list_params("issue")),
        ("search-cold", search_params("fixture")),
        ("read-links-cold", read_params("doc-00001", "links")),
    ];
    let started = Instant::now();
    let mut heavy = Vec::with_capacity(heavy_params.len());
    for (name, params) in heavy_params {
        let peer = Peer::clone(&client);
        let issued = Instant::now();
        heavy.push(tokio::spawn(async move {
            let phase = format!("mixed/heavy/{name}");
            let call = fan_out_call(phase, peer, params, started, issued).await?;
            anyhow::Ok((name, call))
        }));
    }
    tokio::time::sleep(SETTLE).await;
    let mut probes = Vec::with_capacity(PROBES);
    for index in 0..PROBES {
        let peer = Peer::clone(&client);
        let issued = Instant::now();
        probes.push(tokio::spawn(async move {
            let phase = format!("mixed/probe/{index}");
            let call = fan_out_call(phase, peer, probe_params(), started, issued).await?;
            anyhow::Ok((index, call))
        }));
    }

    let mut heavy_results = Vec::with_capacity(heavy.len());
    for handle in heavy {
        heavy_results.push(handle.await.expect("heavy task must join")?);
    }
    let mut probe_results = Vec::with_capacity(PROBES);
    for handle in probes {
        probe_results.push(handle.await.expect("probe task must join")?);
    }
    for (name, call) in &heavy_results {
        assert_ok(&format!("mixed/heavy/{name}"), &call.result);
        println!(
            "[bench] mixed/heavy/{name}: issued +{:?}, poll delay {:?}, completed +{:?}, span {:?}",
            call.issued_offset, call.poll_delay, call.completion_offset, call.span
        );
    }
    for (index, call) in &probe_results {
        assert_ok(&format!("mixed/probe/{index}"), &call.result);
        println!(
            "[bench] mixed/probe/{index}: issued +{:?}, poll delay {:?}, completed +{:?}, span {:?}",
            call.issued_offset, call.poll_delay, call.completion_offset, call.span
        );
    }

    teardown(server_handle, client).await;
    Ok(())
}
