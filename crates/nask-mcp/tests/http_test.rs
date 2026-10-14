// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! HTTP transport integration harness, mirroring the duplex
//! suite in `mcp_test.rs`: the real streamable-HTTP server on an
//! ephemeral loopback port, driven by the real rmcp client over the wire.
//!
//! Covered: the stateless 2026-07-28 discover path and the legacy session
//! path; cross-request mutation serialization; the DNS-rebinding Host
//! check and the Origin allowlist; the binary surface (fail-fast on a
//! non-loopback bind without allowlists) and the in-process `nask mcp`
//! server.
//!
//! The harness compiles only with the `http` feature; the default stdio
//! suite stays untouched.
#![cfg(feature = "http")]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fmt::Write as _;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use nask_core::vault::Vault;
use nask_mcp::NaskServer;
use nask_mcp::http::{HttpOptions, serve_http_on};
use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt,
    model::{CallToolRequestParams, ProtocolVersion, ReadResourceRequestParams},
    transport::StreamableHttpClientTransport,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

type Client = rmcp::service::RunningService<rmcp::RoleClient, TestClient>;

#[derive(Debug, Default, Clone)]
struct TestClient;

impl ClientHandler for TestClient {}

/// Convert a `json!` object literal into the argument map
/// `CallToolRequestParams::with_arguments` expects.
fn args(value: &Value) -> serde_json::Map<String, Value> {
    value.as_object().expect("arguments object").clone()
}

/// Create a fresh temp vault (`.nask/` skeleton only).
fn temp_vault(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-http-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    Vault::init(&dir, "TEST").expect("vault init");
    nask_core::test_support::set_vault_author(&dir, "http-tester")
        .expect("pin the scratch vault author");
    dir
}

/// Start the HTTP transport on an ephemeral loopback port.
async fn start_http(
    root: &Path,
    options: HttpOptions,
) -> (SocketAddr, tokio::task::JoinHandle<anyhow::Result<()>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("bound address");
    let vault = Vault::discover(root).expect("discover vault");
    let server = NaskServer::with_vault(vault).expect("server with vault");
    let handle = tokio::spawn(async move { serve_http_on(listener, server, &options).await });
    (addr, handle)
}

/// Connect the rmcp client over the streamable-HTTP transport.
async fn connect(addr: SocketAddr, lifecycle: ClientLifecycleMode) -> Client {
    let transport = StreamableHttpClientTransport::from_uri(format!("http://{addr}/mcp"));
    TestClient
        .serve_with_lifecycle(transport, lifecycle)
        .await
        .expect("client connects over HTTP")
}

/// The stateless 2026-07-28 lifecycle: `server/discover` plus
/// self-contained per-request metadata, no session.
fn stateless() -> ClientLifecycleMode {
    ClientLifecycleMode::Discover {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
    }
}

/// The legacy session lifecycle: the `initialize` handshake establishes a
/// session id the subsequent requests carry.
const fn legacy() -> ClientLifecycleMode {
    ClientLifecycleMode::Initialize
}

/// The first text block of a call result, or "" when absent.
fn first_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(rmcp::model::ContentBlock::as_text)
        .map(|text| text.text.clone())
        .unwrap_or_default()
}

/// Send one raw HTTP/1.1 request over a fresh connection and return the
/// status code. The security probes set headers (Host/Origin) that the
/// client stack owns, so they speak the wire by hand.
async fn probe_status(addr: SocketAddr, request: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("probe connects");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("probe writes");
    let mut buffer = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let mut chunk = [0_u8; 1024];
        let read = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .expect("probe response within 5s")
            .expect("probe reads");
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buffer);
    head.split_whitespace()
        .nth(1)
        .expect("status code in the response line")
        .parse::<u16>()
        .expect("numeric status code")
}

/// One POST to `/mcp` with the given `Host` and optional `Origin`.
fn post_with_headers(host: &str, origin: Option<&str>) -> String {
    let mut request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nContent-Length: 2\r\n\
         Connection: close\r\n"
    );
    if let Some(origin) = origin {
        let _ = write!(request, "Origin: {origin}\r\n");
    }
    request.push_str("\r\n{}");
    request
}

/// The `nask` CLI binary path — `nask mcp` runs the in-process server.
///
/// `CARGO_BIN_EXE_nask` is only set for the CLI package's own test
/// targets; this package locates the workspace binary the same way the
/// cross-transport equivalence test does.
fn nask_bin() -> PathBuf {
    if let Ok(path) = std::env::var("CARGO_BIN_EXE_nask") {
        return PathBuf::from(path);
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for profile in ["debug", "release"] {
        let path = manifest.join(format!("../../target/{profile}/nask"));
        if path.is_file() {
            return path;
        }
    }
    panic!(
        "the nask CLI binary was not found — the workspace test gate \
         (`cargo test --workspace`) builds it; for this target alone run \
         `cargo build -p nask` first"
    );
}

/// A spawned server process, killed on drop so a failed assertion never
/// leaks a listener.
struct ServerProcess(Child);

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// ---------------------------------------------------------------------------
// Protocol paths: stateless (2026-07-28 discover) and legacy session.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stateless_discover_path_lists_and_calls_tools() {
    let root = temp_vault("stateless");
    let (addr, serve) = start_http(&root, HttpOptions::default()).await;
    let client = connect(addr, stateless()).await;

    let tools = client.list_tools(None).await.expect("tools/list");
    assert!(
        tools.tools.iter().any(|tool| tool.name == "vault_info"),
        "the served tool list must carry vault_info"
    );
    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await
        .expect("vault_info call");
    assert!(
        !result.is_error.unwrap_or(false),
        "vault_info: {}",
        first_text(&result)
    );

    let resource = client
        .read_resource(ReadResourceRequestParams::new("nask://guide"))
        .await
        .expect("resources/read");
    assert!(
        !resource.contents.is_empty(),
        "nask://guide must serve at least one content block"
    );

    serve.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_session_path_lists_and_calls_tools() {
    let root = temp_vault("legacy");
    let (addr, serve) = start_http(&root, HttpOptions::default()).await;
    let client = connect(addr, legacy()).await;

    let tools = client.list_tools(None).await.expect("tools/list");
    assert!(
        tools.tools.iter().any(|tool| tool.name == "vault_info"),
        "the served tool list must carry vault_info"
    );
    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await
        .expect("vault_info call");
    assert!(
        !result.is_error.unwrap_or(false),
        "vault_info: {}",
        first_text(&result)
    );

    serve.abort();
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Cross-request serialization (the shared-instance rule at the wire).
// ---------------------------------------------------------------------------

/// Concurrent append edits, each through its own HTTP session, must all
/// land: the shared instance serializes the read-modify-write cycles. A
/// per-request factory would give every request its own lock and lose
/// updates (the regression the shared-Arc rule exists to prevent).
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: spawn, join, and read-back of the eight appends share the fixture"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_edits_all_land_across_requests() {
    let root = temp_vault("concurrent");
    let (addr, serve) = start_http(&root, HttpOptions::default()).await;
    let setup = connect(addr, legacy()).await;

    let created = setup
        .call_tool(
            CallToolRequestParams::new("doc_create").with_arguments(args(&json!({
                "doc_type": "doc",
                "title": "Concurrent",
            }))),
        )
        .await
        .expect("doc_create call");
    assert!(
        !created.is_error.unwrap_or(false),
        "doc_create: {}",
        first_text(&created)
    );
    let id = created.structured_content.expect("structured content")["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // One session per request; the append class is token-optional, so no
    // expect_version is supplied — the lock-held re-read is the CAS. The
    // comment write travels through the `comments` tool (the one door).
    let mut calls = Vec::new();
    for n in 0..8_u32 {
        let client = connect(addr, legacy()).await;
        let id = id.clone();
        calls.push(tokio::spawn(async move {
            client
                .call_tool(
                    CallToolRequestParams::new("comments").with_arguments(args(&json!({
                        "target": id,
                        "op": "add",
                        "body": format!("comment {n}"),
                    }))),
                )
                .await
        }));
    }
    for (n, call) in calls.into_iter().enumerate() {
        let result = tokio::time::timeout(Duration::from_secs(30), call)
            .await
            .expect("the append resolves")
            .expect("the call task joins")
            .expect("the comments call completes");
        assert!(
            !result.is_error.unwrap_or(false),
            "append {n}: {}",
            first_text(&result)
        );
    }

    // The read tool summarizes large results; the comments inventory is
    // the precise channel for counting what landed.
    let listing = setup
        .call_tool(
            CallToolRequestParams::new("comments")
                .with_arguments(args(&json!({"target": id, "op": "list"}))),
        )
        .await
        .expect("comments call");
    assert!(
        !listing.is_error.unwrap_or(false),
        "comments: {}",
        first_text(&listing)
    );
    let items = listing.structured_content.expect("structured content")["comments"]
        .as_array()
        .expect("comments array")
        .clone();
    assert_eq!(
        items.len(),
        8,
        "every concurrent append must land — cross-request serialization is broken"
    );
    // The listing is an index; read each entry back through `comments
    // show` to confirm every distinct body landed.
    let mut landed: Vec<String> = Vec::new();
    for item in &items {
        let cid = item["id"].as_str().expect("comment id").to_string();
        let shown = setup
            .call_tool(
                CallToolRequestParams::new("comments").with_arguments(args(&json!({
                    "target": id,
                    "op": "show",
                    "comment_id": cid,
                }))),
            )
            .await
            .expect("comments show call");
        assert!(
            !shown.is_error.unwrap_or(false),
            "show {cid}: {}",
            first_text(&shown)
        );
        landed.push(
            shown.structured_content.expect("structured content")["comment"]["body"]
                .as_str()
                .expect("comment body")
                .to_string(),
        );
    }
    for n in 0..8_u32 {
        assert!(
            landed
                .iter()
                .any(|body| body.contains(&format!("comment {n}"))),
            "append {n} was lost: {landed:?}"
        );
    }

    serve.abort();
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Security posture: Host (DNS rebinding) and Origin (CSRF) validation.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_header_is_rejected_by_default() {
    let root = temp_vault("host");
    let (addr, serve) = start_http(&root, HttpOptions::default()).await;

    let evil = probe_status(addr, &post_with_headers("evil.example.com", None)).await;
    assert_eq!(
        evil, 403,
        "a non-loopback Host must be rejected (DNS-rebinding guard)"
    );
    let good = probe_status(
        addr,
        &post_with_headers(&format!("127.0.0.1:{}", addr.port()), None),
    )
    .await;
    assert_ne!(good, 403, "the loopback Host must pass the guard");

    serve.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn origin_allowlist_gates_origins_but_not_native_clients() {
    let root = temp_vault("origin");
    let options = HttpOptions {
        allowed_origins: vec!["http://127.0.0.1:8300".to_string()],
        ..HttpOptions::default()
    };
    let (addr, serve) = start_http(&root, options).await;
    let host = format!("127.0.0.1:{}", addr.port());

    let evil = probe_status(
        addr,
        &post_with_headers(&host, Some("https://evil.example.com")),
    )
    .await;
    assert_eq!(evil, 403, "an unlisted Origin must be rejected");
    let listed = probe_status(
        addr,
        &post_with_headers(&host, Some("http://127.0.0.1:8300")),
    )
    .await;
    assert_ne!(listed, 403, "a listed Origin must pass the guard");
    let absent = probe_status(addr, &post_with_headers(&host, None)).await;
    assert_ne!(
        absent, 403,
        "a request without an Origin must pass the guard"
    );

    // Native clients send no Origin header; the allowlist must not break
    // the protocol path.
    let client = connect(addr, legacy()).await;
    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await
        .expect("vault_info call");
    assert!(
        !result.is_error.unwrap_or(false),
        "vault_info under an Origin allowlist: {}",
        first_text(&result)
    );

    serve.abort();
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Binary surface: fail-fast refusal and the in-process `nask mcp` server.
// ---------------------------------------------------------------------------

#[test]
fn non_loopback_bind_is_refused_without_allowlists() {
    let root = temp_vault("refuse");
    let output = Command::new(nask_bin())
        .current_dir(&root)
        .args(["mcp", "--http", "--bind", "0.0.0.0", "--port", "0"])
        .output()
        .expect("spawn nask mcp");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "the refusal must exit 2; stderr: {stderr}"
    );
    assert!(
        stderr.contains("--allowed-hosts") && stderr.contains("--allowed-origins"),
        "the refusal must name both allowlist flags: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nask_mcp_serves_http_in_process() {
    let root = temp_vault("in-process");
    // Pick a free port, then let the CLI pass it to the in-process server.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("probe bind")
        .local_addr()
        .expect("probe address")
        .port();
    let mut process = ServerProcess(
        Command::new(nask_bin())
            .current_dir(&root)
            .args([
                "mcp",
                "--http",
                "--bind",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn nask mcp"),
    );
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("address");

    // Wait for the server to accept connections; report the child's
    // stderr if it exited instead.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if TcpStream::connect(addr).await.is_ok() {
            break;
        }
        if let Some(status) = process.0.try_wait().expect("child status") {
            let mut stderr = String::new();
            if let Some(mut pipe) = process.0.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("nask mcp exited before serving ({status:?}): {stderr}");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the in-process HTTP server did not start within 15s"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let client = connect(addr, legacy()).await;
    let result = client
        .call_tool(CallToolRequestParams::new("vault_info"))
        .await
        .expect("vault_info call");
    assert!(
        !result.is_error.unwrap_or(false),
        "vault_info through `nask mcp`: {}",
        first_text(&result)
    );

    drop(process);
    let _ = std::fs::remove_dir_all(&root);
}
