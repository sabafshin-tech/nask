// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! MCP stdout purity: this test drives `nask mcp` (the in-process server
//! inside the `nask` binary) over piped stdio with an initialize +
//! tools/list payload — every non-empty stdout line must be a JSON-RPC
//! frame, no tracing/log noise.

#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The `nask` CLI binary path — the server runs in process behind the
/// `nask mcp` subcommand.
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

/// True when `line` looks like a `tracing_subscriber::fmt` log line (the
/// default fmt layout is `TIMESTAMP  LEVEL target: message`; an ANSI
/// escape prefix also marks log output). Nothing of that shape may reach
/// stdout.
fn is_tracing_log_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let has_level = [" INFO ", " WARN ", " ERROR ", " DEBUG ", " TRACE "]
        .iter()
        .any(|level| trimmed.contains(level));
    has_level || trimmed.starts_with('\u{1b}')
}

#[test]
fn mcp_server_stdout_is_pure_jsonrpc_no_log_noise() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-mcp-stdout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    nask_core::vault::Vault::init(&dir, "TEST").expect("init vault");

    let mut child = Command::new(nask_bin())
        .arg("mcp")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask mcp");

    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2026-07-28\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"0\"}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
        )
        .expect("write requests");

    // Close stdin so the server sees EOF and exits. Without this the
    // `read_to_string` below blocks forever — the server keeps waiting for
    // more requests and the test suite would hang here.
    drop(child.stdin.take());

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    child.wait().ok();

    // Every non-empty stdout line must be valid JSON-RPC (start with '{').
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(!lines.is_empty(), "expected responses, got nothing");
    // Sanity check: both requests were actually served before EOF.
    assert!(
        stdout.contains("\"id\":2"),
        "missing tools/list response in: {stdout}"
    );
    for line in &lines {
        assert!(
            line.trim_start().starts_with('{'),
            "stdout polluted with non-JSON: {line:?}"
        );
        assert!(
            !is_tracing_log_line(line),
            "stdout polluted with log line: {line:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The desktop-launch `NoVault` UX: a server started where no vault
/// exists must fail LOUDLY naming `NASK_VAULT` as the desktop fix — not
/// just "run `nask init` first", which a chat-client user may not be
/// able to do from the terminal.
#[test]
fn mcp_server_no_vault_error_mentions_nask_vault() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-mcp-novault-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create no-vault dir");

    let output = Command::new(nask_bin())
        .arg("mcp")
        .current_dir(&dir)
        .env_remove("NASK_VAULT")
        .stdin(Stdio::null())
        .output()
        .expect("spawn nask mcp in a no-vault dir");
    assert!(
        !output.status.success(),
        "no-vault startup must fail (status={:?})",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("NASK_VAULT"),
        "NoVault error must mention NASK_VAULT as the desktop fix: {stderr}"
    );
    assert!(
        stderr.contains("nask init"),
        "NoVault error must keep the `nask init` terminal path: {stderr}"
    );
    assert!(
        stderr.contains(&dir.display().to_string()),
        "NoVault error must name the start path: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The set-but-invalid `NASK_VAULT` sub-case: when the env
/// var points nowhere, the error must name the offending value and
/// advise fixing it — never the same "set `NASK_VAULT`" advice that
/// would be wrong when it is already set.
#[test]
fn mcp_server_no_vault_env_invalid_path_names_the_offending_value() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-novault-env-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create no-vault dir");
    let bogus = dir.join("does-not-exist");

    let output = Command::new(nask_bin())
        .arg("mcp")
        .current_dir(&dir)
        .env("NASK_VAULT", &bogus)
        .stdin(Stdio::null())
        .output()
        .expect("spawn nask mcp with an invalid NASK_VAULT");
    assert!(
        !output.status.success(),
        "invalid-NASK_VAULT startup must fail (status={:?})",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("NASK_VAULT is set to"),
        "must name the set-but-invalid variable: {stderr}"
    );
    assert!(
        stderr.contains(&bogus.display().to_string()),
        "must name the offending NASK_VAULT value: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// One request → one response line (the smoke runs sequentially; the
/// server answers strictly in order on stdio).
fn exchange(
    stdin: &mut std::process::ChildStdin,
    reader: &mut std::io::BufReader<std::process::ChildStdout>,
    id: u64,
    method: &str,
    params: &serde_json::Value,
) -> serde_json::Value {
    use std::io::BufRead as _;
    let frame = serde_json::json!({
        "jsonrpc": "2.0", "id": id, "method": method,
        "params": params,
    });
    writeln!(stdin, "{frame}").expect("write request");
    stdin.flush().expect("flush request");
    let mut line = String::new();
    reader.read_line(&mut line).expect("read response");
    let response: serde_json::Value =
        serde_json::from_str(line.trim()).expect("response must be JSON-RPC");
    assert_eq!(
        response["id"], id,
        "response matches the request: {response}"
    );
    response
}

/// End-to-end stdio smoke over the folded
/// block-element ops: raw JSON-RPC frames against the real server
/// binary — `tools/list` shows the folded surface (no retired tool
/// names), one `edit` batch exercises six of the new op kinds, and a
/// stale token is rejected with the structured `{applied: false}`
/// verdict shape. Every stdout line stays a JSON-RPC frame.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one stdio checklist: handshake, surface census, seeded doc, six-op batch, stale rejection, purity sweep"
)]
#[expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
fn stdio_smoke_folded_block_element_ops() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-mcp-smoke-s3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    nask_core::vault::Vault::init(&dir, "TEST").expect("init vault");

    let mut child = Command::new(nask_bin())
        .arg("mcp")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask mcp");
    let stdin = child.stdin.as_mut().expect("stdin");

    let mut reader = std::io::BufReader::new(child.stdout.take().expect("stdout"));

    // Handshake.
    exchange(
        stdin,
        &mut reader,
        1,
        "initialize",
        &serde_json::json!({
            "protocolVersion": "2026-07-28",
            "capabilities": {},
            "clientInfo": {"name": "smoke", "version": "0"}
        }),
    );

    // The folded surface: the retired tool names are GONE from
    // tools/list; the unified `edit` tool carries the element and
    // relationship ops, `search` carries the query pair via its `scope`
    // param, `elements` carries the element view reads, `read`
    // carries the doc_read family via its `view` enum, and `list`
    // carries `doc_list`/`issue_list` with `issue_subtask_set` absorbed
    // into `issue_update` — the router holds 23 tools.
    let list = exchange(stdin, &mut reader, 2, "tools/list", &serde_json::json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        names.len(),
        23,
        "18 router tools + resource_get + delete/restore + issue_archive + \
         reindex + config/config_set + doctor_fix + vault_fmt + archive_hydrate: {names:?}"
    );
    for retired in [
        "doc_read",
        "doc_toc",
        "doc_section_read",
        "doc_table_rows",
        "doc_links",
        "doc_category_get",
        "doc_frontmatter_get",
        "doc_frontmatter_list",
        "doc_section_add",
        "doc_section_move",
        "doc_section_delete",
        "doc_table_insert_row",
        "doc_table_insert_column",
        "doc_item_add",
        "doc_callout_add",
        "doc_codeblock_add",
        "doc_codeblock_edit",
        "doc_codeblock_remove",
        "doc_details_add",
        "doc_details_edit",
        "doc_details_remove",
        "doc_line_insert",
        "doc_line_replace",
        "doc_line_remove",
        "ping",
        "doc_query",
        "issue_query",
    ] {
        assert!(!names.contains(&retired), "{retired} must be retired");
    }
    assert!(names.contains(&"edit"), "the unified edit tool is live");

    // Seed a doc with a table via doc_create.
    let created = exchange(
        stdin,
        &mut reader,
        3,
        "tools/call",
        &serde_json::json!({
            "name": "doc_create",
            "arguments": {
                "doc_type": "doc",
                "title": "Smoke",
                "body": "# Smoke\n\n## Data\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n"
            }
        }),
    );
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("doc id")
        .to_string();

    // Read the version token (the read → edit loop).
    let read = exchange(
        stdin,
        &mut reader,
        4,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": id}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();

    // ONE batch exercising six folded op kinds.
    let applied = exchange(
        stdin,
        &mut reader,
        5,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": id,
                "expect_version": version,
                "operations": [
                    {"op": "section_add", "path": ["Smoke"], "content": "## Tests\n\nAll green."},
                    {"op": "table_insert_row", "path": ["Smoke", "Data"], "row": ["3", "4"]},
                    {"op": "item_add", "path": ["Smoke"], "item": "ship it"},
                    {"op": "callout_add", "path": ["Smoke"], "kind": "note", "text": "check the gates"},
                    {"op": "codeblock_add", "lang": "rust", "content": "fn main() {}"},
                    {"op": "details_add", "summary": "Gate output", "content": "All green."}
                ]
            }
        }),
    );
    let result = &applied["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{applied}");
    let elements = result["structuredContent"]["elements"]
        .as_array()
        .expect("element reports");
    assert_eq!(elements.len(), 6, "one report per folded op: {elements:?}");
    let details: Vec<&str> = elements
        .iter()
        .flat_map(|element| element["details"].as_array().expect("details"))
        .filter_map(serde_json::Value::as_str)
        .collect();
    for phrase in [
        r#"added section "Tests" after ["Smoke"]"#,
        r#"inserted row into table in section ["Smoke", "Data"]"#,
        r#"added list item "ship it" to section ["Smoke"]"#,
        r#"added NOTE callout to section ["Smoke"]"#,
        "added code block 1 (lang: rust)",
        "added details block 1 (\"Gate output\")",
    ] {
        assert!(
            details.contains(&phrase),
            "missing porcelain phrase {phrase}: {details:?}"
        );
    }
    let applied_version = result["structuredContent"]["version"]
        .as_str()
        .expect("new version")
        .to_string();
    assert_ne!(applied_version, version, "version advances on success");

    // Stale-token rejection: the ORIGINAL token is now stale (the batch
    // above wrote); the rejection shape is `{applied: false, ops[...]}`.
    let stale = exchange(
        stdin,
        &mut reader,
        6,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": id,
                "expect_version": version,
                "operations": [{"op": "codeblock_remove", "index": 1}]
            }
        }),
    );
    let error_text = stale["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        error_text.contains("\"applied\":false"),
        "structured rejection shape on the wire: {error_text}"
    );
    assert!(
        error_text.contains("stale"),
        "stale diagnosis present: {error_text}"
    );
    assert!(
        error_text.contains("re-read"),
        "recovery guidance present: {error_text}"
    );

    // Close stdin so the server sees EOF and exits.
    drop(child.stdin.take());
    let mut leftover = String::new();
    reader.read_to_string(&mut leftover).expect("drain stdout");
    child.wait().expect("server exits after EOF");

    // Stdout purity: every line (including the ones consumed above)
    // must have been a JSON-RPC frame, never log noise.
    for line in leftover.lines().filter(|l| !l.trim().is_empty()) {
        assert!(
            line.trim_start().starts_with('{'),
            "stdout polluted with non-JSON: {line:?}"
        );
        assert!(
            !is_tracing_log_line(line),
            "stdout polluted with log line: {line:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// End-to-end stdio smoke over the folded
/// relationships ops: raw JSON-RPC frames against the real server
/// binary — related/supersedes/comment adds reachable on BOTH entities
/// through `edit`, the `supersedes` pair running alone, a stale token
/// rejected with the structured `{applied: false}` verdict shape, the
/// `nask://reference/op` resource readable, and the `edit` description
/// within the 400-char op-vocabulary budget. Every stdout line stays a
/// JSON-RPC frame.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one stdio checklist: handshake, surface census + description budget, two-entity fixtures, related/comment/supersedes batches, stale rejection, resource read, purity sweep"
)]
#[expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
fn stdio_smoke_folded_relationship_ops() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-mcp-smoke-s4-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    nask_core::vault::Vault::init(&dir, "TEST").expect("init vault");
    nask_core::test_support::set_vault_author(&dir, "stdio-tester")
        .expect("pin the scratch vault author");

    let mut child = Command::new(nask_bin())
        .arg("mcp")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask mcp");
    let stdin = child.stdin.as_mut().expect("stdin");

    let mut reader = std::io::BufReader::new(child.stdout.take().expect("stdout"));

    // Handshake.
    exchange(
        stdin,
        &mut reader,
        1,
        "initialize",
        &serde_json::json!({
            "protocolVersion": "2026-07-28",
            "capabilities": {},
            "clientInfo": {"name": "smoke", "version": "0"}
        }),
    );

    // Surface census: the 10 relationships-mutation names are gone, the
    // 12 list reads route per capability (7 kind leaves fold into
    // `elements`, the comment pair into `comments`, the supersede pair
    // and `issue_deps_list` into `read`), the 8-tool doc_read family
    // folds into `read`'s view enum, and the edit description carries the
    // op-vocab summary within the 400-char budget.
    let list = exchange(stdin, &mut reader, 2, "tools/list", &serde_json::json!({}));
    let tools = list["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        names.len(),
        23,
        "18 router tools + resource_get + delete/restore + issue_archive + \
         reindex + config/config_set + doctor_fix + vault_fmt + archive_hydrate: {names:?}"
    );
    for retired in [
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
        "doc_line_insert",
        "doc_line_replace",
        "doc_line_remove",
        "ping",
        "doc_query",
        "issue_query",
        "doc_read",
        "doc_toc",
        "doc_section_read",
        "doc_table_rows",
        "doc_links",
        "doc_category_get",
        "doc_frontmatter_get",
        "doc_frontmatter_list",
        "doc_list",
        "issue_list",
        "issue_subtask_set",
    ] {
        assert!(!names.contains(&retired), "{retired} must be retired");
    }
    assert!(
        names.contains(&"elements"),
        "elements is the list-fold successor"
    );
    assert!(
        names.contains(&"read"),
        "read is the read-family fold successor"
    );
    assert!(
        names.contains(&"list"),
        "list is the entity-listing fold successor"
    );
    let edit_tool = tools
        .iter()
        .find(|tool| tool["name"] == "edit")
        .expect("the unified edit tool is live");
    let description = edit_tool["description"].as_str().expect("description");
    assert!(
        description.chars().count() <= 400,
        "edit description over the 400-char budget: {} chars",
        description.chars().count()
    );

    // Fixtures: two docs (supersedes edge) and two issues (the same).
    let mut make_doc = |id: u64, title: &str| {
        exchange(
            stdin,
            &mut reader,
            id,
            "tools/call",
            &serde_json::json!({
                "name": "doc_create",
                "arguments": {"doc_type": "doc", "title": title, "body": format!("# {title}\n")}
            }),
        )
    };
    let doc1 = make_doc(3, "Alpha")["result"]["structuredContent"]["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let doc2 = make_doc(4, "Beta")["result"]["structuredContent"]["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let mut make_issue = |id: u64, title: &str| {
        exchange(
            stdin,
            &mut reader,
            id,
            "tools/call",
            &serde_json::json!({"name": "issue_create", "arguments": {"title": title}}),
        )
    };
    let issue1 = make_issue(5, "First")["result"]["structuredContent"]["id"]
        .as_str()
        .expect("issue id")
        .to_string();
    let issue2 = make_issue(6, "Second")["result"]["structuredContent"]["id"]
        .as_str()
        .expect("issue id")
        .to_string();

    // DOC: related_add (uri trio arm) chains with a body-content op —
    // two element reports, one batch.
    let read = exchange(
        stdin,
        &mut reader,
        7,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": doc1}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let applied = exchange(
        stdin,
        &mut reader,
        8,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": doc1,
                "expect_version": version,
                "operations": [
                    {"op": "related_add", "uri": "https://example.com/spec", "label": "spec"},
                    {"op": "codeblock_add", "lang": "text", "content": "looks good"}
                ]
            }
        }),
    );
    let result = &applied["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{applied}");
    let details: Vec<String> = result["structuredContent"]["elements"]
        .as_array()
        .expect("element reports")
        .iter()
        .flat_map(|element| {
            element["details"]
                .as_array()
                .expect("details")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        details
            .iter()
            .any(|d| d.contains("added") && d.contains("https://example.com/spec")),
        "related_add porcelain detail present: {details:?}"
    );
    assert!(
        details.iter().any(|d| d.contains("added code block")),
        "codeblock_add porcelain detail present: {details:?}"
    );

    // DOC: the comment write travels through the `comments` tool — the
    // family's one door (the `edit` wire carries no comment ops).
    let added = exchange(
        stdin,
        &mut reader,
        80,
        "tools/call",
        &serde_json::json!({
            "name": "comments",
            "arguments": {"target": doc1, "op": "add", "body": "looks good"}
        }),
    );
    let result = &added["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{added}");
    assert_eq!(
        result["structuredContent"]["comment"]["body"],
        serde_json::json!("looks good"),
        "the comments tool returns the appended comment verbatim: {added}"
    );
    assert_eq!(
        result["structuredContent"]["comments"][0]["id"],
        serde_json::json!("c1"),
        "the refreshed index carries the new comment: {added}"
    );

    // The retired op tag rejects loudly on the edit wire, naming the
    // successor tool.
    let retired = exchange(
        stdin,
        &mut reader,
        82,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": doc1,
                "operations": [{"op": "comment_add", "body": "late"}]
            }
        }),
    );
    let error_text = retired["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        error_text.contains("comments"),
        "the retired comment op names the successor tool: {error_text}"
    );

    // DOC: the supersedes pair runs ALONE (delegated, links seam writes
    // both entities).
    let read = exchange(
        stdin,
        &mut reader,
        9,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": doc1}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let applied = exchange(
        stdin,
        &mut reader,
        10,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": doc1,
                "expect_version": version,
                "operations": [{"op": "supersedes_add", "target": doc2}]
            }
        }),
    );
    let result = &applied["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{applied}");
    let details: Vec<String> = result["structuredContent"]["elements"]
        .as_array()
        .expect("element reports")
        .iter()
        .flat_map(|element| {
            element["details"]
                .as_array()
                .expect("details")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        details
            .iter()
            .any(|d| d.contains("added supersedes edge") && d.contains(&doc2)),
        "supersedes_add porcelain detail present: {details:?}"
    );

    // ISSUE: related_add (issue trio arm) + body-content op on a live
    // issue.
    let read = exchange(
        stdin,
        &mut reader,
        11,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": issue1}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let applied = exchange(
        stdin,
        &mut reader,
        12,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": issue1,
                "expect_version": version,
                "operations": [
                    {"op": "related_add", "issue": issue2},
                    {"op": "codeblock_add", "lang": "text", "content": "triaged"}
                ]
            }
        }),
    );
    let result = &applied["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{applied}");
    let details: Vec<String> = result["structuredContent"]["elements"]
        .as_array()
        .expect("element reports")
        .iter()
        .flat_map(|element| {
            element["details"]
                .as_array()
                .expect("details")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        details
            .iter()
            .any(|d| d.contains("added") && d.contains(&issue2)),
        "issue related_add porcelain detail present: {details:?}"
    );
    assert!(
        details.iter().any(|d| d.contains("added code block")),
        "issue codeblock_add porcelain detail present: {details:?}"
    );

    // ISSUE: the comment write lands through the `comments` tool on the
    // struct-threaded side.
    let added = exchange(
        stdin,
        &mut reader,
        81,
        "tools/call",
        &serde_json::json!({
            "name": "comments",
            "arguments": {"target": issue1, "op": "add", "body": "triaged"}
        }),
    );
    let result = &added["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{added}");
    assert_eq!(
        result["structuredContent"]["comment"]["body"],
        serde_json::json!("triaged"),
        "the issue-side comment lands verbatim: {added}"
    );

    // ISSUE: supersedes runs alone through the links seam.
    let read = exchange(
        stdin,
        &mut reader,
        13,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": issue1}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let applied = exchange(
        stdin,
        &mut reader,
        14,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": issue1,
                "expect_version": version,
                "operations": [{"op": "supersedes_add", "target": issue2}]
            }
        }),
    );
    let result = &applied["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{applied}");

    // Stale-token rejection: doc1's FIRST token is long stale; the
    // rejection shape is `{applied: false, ops[...]}` with recovery
    // guidance.
    let stale = exchange(
        stdin,
        &mut reader,
        15,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": doc1,
                "expect_version": "stale-token",
                "operations": [{"op": "related_add", "uri": "https://example.com/late"}]
            }
        }),
    );
    let error_text = stale["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        error_text.contains("\"applied\":false"),
        "structured rejection shape on the wire: {error_text}"
    );
    assert!(
        error_text.contains("stale"),
        "stale diagnosis present: {error_text}"
    );
    assert!(
        error_text.contains("re-read"),
        "recovery guidance present: {error_text}"
    );

    // The line ops are reachable through `edit` on
    // the same live stdio session (insert then remove around an anchor),
    // each reporting the porcelain detail line. A fresh doc keeps the
    // anchor unambiguous and the insert lint-clean (prose after prose).
    let seeded = exchange(
        stdin,
        &mut reader,
        16,
        "tools/call",
        &serde_json::json!({
            "name": "doc_create",
            "arguments": {"doc_type": "doc", "title": "Line op",
                "body": "# Line op\n\n## Summary\n\nsum line\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n"}
        }),
    );
    let line_doc = seeded["result"]["structuredContent"]["id"]
        .as_str()
        .expect("doc id")
        .to_string();
    let read = exchange(
        stdin,
        &mut reader,
        17,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": line_doc}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let inserted = exchange(
        stdin,
        &mut reader,
        18,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": line_doc,
                "expect_version": version,
                "operations": [{"op": "line_insert", "anchor": "sum line", "content": "s1 line"}]
            }
        }),
    );
    let result = &inserted["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{inserted}");
    let line_details: Vec<String> = result["structuredContent"]["elements"]
        .as_array()
        .expect("element reports")
        .iter()
        .flat_map(|element| {
            element["details"]
                .as_array()
                .expect("details")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        line_details
            .iter()
            .any(|d| d.contains("inserted line(s) after")),
        "line_insert porcelain detail present: {line_details:?}"
    );
    assert!(
        line_details.iter().any(|d| d.contains("resolved to line")),
        "resolved target line reported: {line_details:?}"
    );
    let read = exchange(
        stdin,
        &mut reader,
        19,
        "tools/call",
        &serde_json::json!({"name": "read", "arguments": {"target": line_doc}}),
    );
    let version = read["result"]["structuredContent"]["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let removed = exchange(
        stdin,
        &mut reader,
        20,
        "tools/call",
        &serde_json::json!({
            "name": "edit",
            "arguments": {
                "target": line_doc,
                "expect_version": version,
                "operations": [{"op": "line_remove", "anchor": "s1 line"}]
            }
        }),
    );
    let result = &removed["result"];
    assert_eq!(result["isError"], serde_json::json!(false), "{removed}");
    let line_details: Vec<String> = result["structuredContent"]["elements"]
        .as_array()
        .expect("element reports")
        .iter()
        .flat_map(|element| {
            element["details"]
                .as_array()
                .expect("details")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        line_details.iter().any(|d| d.contains("removed line")),
        "line_remove porcelain detail present: {line_details:?}"
    );

    // The op-reference resource is listed and readable.
    let listed = exchange(
        stdin,
        &mut reader,
        21,
        "resources/list",
        &serde_json::json!({}),
    );
    let uris: Vec<&str> = listed["result"]["resources"]
        .as_array()
        .expect("resources array")
        .iter()
        .filter_map(|resource| resource["uri"].as_str())
        .collect();
    assert!(
        uris.contains(&"nask://reference/op"),
        "op-reference listed: {uris:?}"
    );
    let reference = exchange(
        stdin,
        &mut reader,
        22,
        "resources/read",
        &serde_json::json!({"uri": "nask://reference/op"}),
    );
    let text = reference["result"]["contents"][0]["text"]
        .as_str()
        .expect("op-reference text");
    assert!(
        text.contains("`related_add`")
            && text.contains("`supersedes_add`")
            && text.contains("`line_insert`"),
        "op-reference documents the relationships and line ops"
    );

    // Close stdin so the server sees EOF and exits.
    drop(child.stdin.take());
    let mut leftover = String::new();
    reader.read_to_string(&mut leftover).expect("drain stdout");
    child.wait().expect("server exits after EOF");

    // Stdout purity: every line (including the ones consumed above)
    // must have been a JSON-RPC frame, never log noise.
    for line in leftover.lines().filter(|l| !l.trim().is_empty()) {
        assert!(
            line.trim_start().starts_with('{'),
            "stdout polluted with non-JSON: {line:?}"
        );
        assert!(
            !is_tracing_log_line(line),
            "stdout polluted with log line: {line:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
