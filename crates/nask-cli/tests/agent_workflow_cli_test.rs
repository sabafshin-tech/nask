// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Gate 4's cross-transport companion: the version-token chain across
//! the CLI and MCP faces.
//!
//! The main gate (`crates/nask-mcp/tests/agent_workflow_test.rs`)
//! proves read→edit→edit coherence on ONE transport; THIS companion
//! proves the two fronts agree byte-for-byte on the token itself:
//!
//! - Leg A (CLI write → MCP edit): `nask doc create` writes the doc,
//!   `nask read --json` yields token T — the MCP `read` tool MUST
//!   return exactly T, the MCP `edit` bound to T MUST succeed, and the
//!   resulting token MUST equal what `nask read --json` reports next.
//! - Leg B (MCP write → CLI edit): the MCP `doc_create` tool writes
//!   the doc, the CLI `nask read --json` yields T — the CLI `nask edit`
//!   bound to T MUST succeed, and the MCP `read` MUST agree on the
//!   resulting token.
//!
//! Why a subprocess MCP server: the CLI must not link `nask-mcp`, so
//! the MCP face is driven the way agents drive it — the real `nask mcp`
//! server over piped stdio with raw JSON-RPC frames; `nask mcp` execs
//! the sibling `nask-mcp` binary in place.
//! Determinism: strict request→response exchanges, no sleeps, no
//! polling; scratch vault removed at the end.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::io::{BufRead as _, Write as _};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

use serde_json::Value;

/// The `nask` binary with a deterministic actor (the author chain's
/// `NASK_ACTOR` stage — the CLI never falls back to the OS user).
fn nask(dir: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nask"));
    command.current_dir(dir).env("NASK_ACTOR", "agent-workflow");
    command
}

/// Run one CLI command, asserting success and returning stdout.
fn run(command: &mut Command) -> String {
    let output = command.output().expect("nask subprocess must spawn");
    assert!(
        output.status.success(),
        "nask {:?} failed: {}",
        command.get_args().collect::<Vec<_>>(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout is utf-8")
}

/// One JSON-RPC request → its response (stdio serves strictly in
/// order), asserting the id matches.
fn exchange(
    stdin: &mut ChildStdin,
    reader: &mut std::io::BufReader<ChildStdout>,
    id: u64,
    method: &str,
    params: &Value,
) -> Value {
    let frame = serde_json::json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": params,
    });
    writeln!(stdin, "{frame}").expect("write request");
    stdin.flush().expect("flush request");
    let mut line = String::new();
    reader.read_line(&mut line).expect("read response");
    let response: Value = serde_json::from_str(line.trim()).expect("response must be JSON-RPC");
    assert_eq!(
        response["id"], id,
        "response matches the request: {response}"
    );
    response
}

/// One MCP tools/call asserting success; returns the structured
/// content (the wire's JSON field asserts, never whole-frame greps).
fn call_tool(
    stdin: &mut ChildStdin,
    reader: &mut std::io::BufReader<ChildStdout>,
    id: u64,
    tool: &str,
    arguments: &Value,
) -> Value {
    let response = exchange(
        stdin,
        reader,
        id,
        "tools/call",
        &serde_json::json!({"name": tool, "arguments": arguments}),
    );
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{tool} must succeed: {response}");
    result["structuredContent"].clone()
}

/// The MCP `read` tool's version token for a target.
fn mcp_read_version(
    stdin: &mut ChildStdin,
    reader: &mut std::io::BufReader<ChildStdout>,
    id: &mut u64,
    target: &str,
) -> String {
    *id += 1;
    let json = call_tool(
        stdin,
        reader,
        *id,
        "read",
        &serde_json::json!({ "target": target }),
    );
    json["version"].as_str().expect("version field").to_string()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one cross-transport checklist: both legs read as one token chain"
)]
fn gate4c_version_tokens_agree_across_cli_and_mcp_transports() {
    let dir = std::env::temp_dir().join(format!("nask-cli-agent-workflow-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");

    // The vault and the MCP server face. `nask mcp` execs the sibling
    // `nask-mcp` binary (built alongside by the workspace build), so
    // this child IS the real server over stdio.
    run(nask(&dir).args(["init", "--prefix", "TEST"]));
    let mut server = nask(&dir)
        .args(["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `nask mcp` (the sibling nask-mcp binary must be built)");
    let stdin = server.stdin.as_mut().expect("stdin");
    let stdout = server.stdout.take().expect("stdout");
    let mut reader = std::io::BufReader::new(stdout);

    // Handshake (the 2026-07-28 negotiation, as agents do).
    exchange(
        stdin,
        &mut reader,
        1,
        "initialize",
        &serde_json::json!({
            "protocolVersion": "2026-07-28",
            "capabilities": {},
            "clientInfo": {"name": "agent-workflow", "version": "0"}
        }),
    );

    // ------------------------------------------------------------------
    // Leg A — CLI write → MCP edit.
    // ------------------------------------------------------------------
    run(nask(&dir).args(["doc", "create", "--type", "doc", "--title", "Cross A"]));

    let cli_json: Value =
        serde_json::from_str(run(nask(&dir).args(["read", "cross-a", "--json"])).trim())
            .expect("read --json is a JSON object");
    let cli_token = cli_json["version"].as_str().expect("version").to_string();

    // The MCP read returns EXACTLY the CLI's token — byte-for-byte.
    let mut id = 1u64;
    let mcp_token_a = mcp_read_version(stdin, &mut reader, &mut id, "cross-a");
    assert_eq!(
        mcp_token_a, cli_token,
        "MCP read must agree byte-for-byte with the CLI write's token"
    );

    // The MCP edit bound to the CLI-minted token succeeds.
    id += 1;
    let edited = call_tool(
        stdin,
        &mut reader,
        id,
        "edit",
        &serde_json::json!({
            "target": "cross-a", "expect_version": cli_token,
            "operations": [{"op": "codeblock_add", "lang": "rust", "content": "let a = 1;\n"}],
        }),
    );
    let mcp_new_token = edited["version"].as_str().expect("version").to_string();
    assert_ne!(mcp_new_token, cli_token, "the edit must advance the token");

    // The CLI read reports exactly the MCP edit's resulting token.
    let after_json: Value =
        serde_json::from_str(run(nask(&dir).args(["read", "cross-a", "--json"])).trim())
            .expect("read --json is a JSON object");
    assert_eq!(
        after_json["version"].as_str().expect("version"),
        mcp_new_token,
        "CLI read must agree byte-for-byte with the MCP edit's resulting token"
    );

    // ------------------------------------------------------------------
    // Leg B — MCP write → CLI edit.
    // ------------------------------------------------------------------
    id += 1;
    let created = call_tool(
        stdin,
        &mut reader,
        id,
        "doc_create",
        &serde_json::json!({ "doc_type": "doc", "title": "Cross B" }),
    );
    let path = created["path"].as_str().expect("doc path").to_string();
    let stem = path
        .rsplit('/')
        .next()
        .expect("file name")
        .trim_end_matches(".md")
        .to_string();

    let cli_json_b: Value =
        serde_json::from_str(run(nask(&dir).args(["read", &stem, "--json"])).trim())
            .expect("read --json is a JSON object");
    let cli_token_b = cli_json_b["version"].as_str().expect("version").to_string();
    let mcp_token_b = mcp_read_version(stdin, &mut reader, &mut id, &stem);
    assert_eq!(
        mcp_token_b, cli_token_b,
        "MCP read must agree byte-for-byte with the CLI read of the MCP-written doc"
    );

    // The CLI edit bound to the token both faces agree on succeeds; a
    // line UPDATE keeps the line count and adds no lint findings (the
    // baseline-diff gate only tolerates findings it did not introduce).
    let target_line = cli_json_b["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .find(|line| {
            line["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("<2-4 sentences"))
        })
        .map(|line| line["number"].as_u64().expect("line number"))
        .expect("the template's Summary placeholder line");
    let content_path = dir.join("cli-edit-content.txt");
    fs::write(&content_path, "The point, recorded by the CLI face.")
        .expect("write edit content (transport rule: content never rides argv)");
    let edit_json: Value = serde_json::from_str(
        run(nask(&dir).args([
            "edit",
            &stem,
            "--expect-version",
            &cli_token_b,
            "--kind",
            "update",
            "--range",
            &target_line.to_string(),
            &target_line.to_string(),
            "--content",
            &format!("@{}", content_path.display()),
            "--json",
        ]))
        .trim(),
    )
    .expect("edit --json is a JSON object");
    let cli_new_token = edit_json["version"].as_str().expect("version").to_string();
    assert_ne!(
        cli_new_token, cli_token_b,
        "the CLI edit must advance the token"
    );

    // The MCP read returns exactly the CLI edit's resulting token.
    let mcp_after = mcp_read_version(stdin, &mut reader, &mut id, &stem);
    assert_eq!(
        mcp_after, cli_new_token,
        "MCP read must agree byte-for-byte with the CLI edit's resulting token"
    );

    // Shutdown: EOF on stdin ends the server cleanly.
    drop(server.stdin.take());
    server.wait().expect("server exits on EOF");
    let _ = fs::remove_dir_all(&dir);
}
