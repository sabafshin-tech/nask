// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The scripted agent-workflow suite: ONE integration test file driving
//! the REAL `serve()` path over `tokio::io::duplex` (the established
//! `mcp_test.rs` / `concurrent_search_test.rs` shape — no stdio, no
//! sockets) through six gates. Each gate is self-contained; `cargo test
//! --test agent_workflow` verifies the surface.
//!
//! Gates:
//! 1. Parallel search fan-out after write.
//! 2. `code:`/`links:` member match on multi-value docs.
//! 3. Splice edit on a lint-dirty doc.
//! 4. read→edit→edit token coherence.
//! 5. Gating preset membership pin.
//! 6. Resources byte-parity (`resource_get` vs `resources/read`).
//!
//! Determinism rules (normative): NO `tokio::time` anywhere in this
//! file, no sleeps, no polling loops, no fixed timeouts; no network, no
//! external processes. Concurrency is `tokio::spawn` + join only —
//! contention provides determinism. Every gate uses its own fresh temp
//! vault (no cross-gate coupling, parallel test execution safe) and
//! cleans it up. Assertion style is structured-content JSON field
//! asserts (the `mcp_test.rs` idiom), never string-grepping whole
//! frames.
//!
//! Transport note: gate 4's cross-transport companion (CLI write → MCP
//! edit, and vice versa) lives in `crates/nask-cli/tests/
//! agent_workflow_cli_test.rs` — the companion drives the real
//! `nask mcp` stdio server (in process inside that child) with raw
//! JSON-RPC frames.
//!
//! Vocabulary note: the "`line_insert` blank-line-fix op" is the folded
//! coordinate splice `{"kind": "insert", "range": [n, n]}` on the
//! wire; there is no `doc_line_insert` tool (the line trio folds into
//! `edit`).
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::vault::Vault;
use nask_mcp::NaskServer;
use rmcp::{
    ClientHandler, RoleClient, ServiceExt,
    model::{CallToolRequestParams, ContentBlock, ReadResourceRequestParams, ResourceContents},
    service::Peer,
};
use serde_json::json;

/// The pipelining client handle. `RunningService` Derefs to
/// [`rmcp::service::Peer`], which is `Clone` — every fan-out task
/// carries its own peer while the requests share the ONE session; the
/// shared helpers below take the `Peer` so both shapes fit.
type Client = rmcp::service::RunningService<RoleClient, TestClient>;

#[derive(Debug, Default, Clone)]
struct TestClient;

impl ClientHandler for TestClient {}

/// Convert a `json!` object literal into the `JsonObject` argument map
/// `CallToolRequestParams::with_arguments` expects.
fn args(value: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    value.as_object().expect("arguments object").clone()
}

/// A fresh temp vault for ONE gate (no cross-gate coupling). Returns
/// the scratch root (cleaned up by the gate) and the vault handle.
fn temp_vault(name: &str) -> (std::path::PathBuf, Vault) {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-agent-workflow-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = Vault::init(&dir, "TEST").expect("vault init");
    nask_core::test_support::set_vault_author(&dir, "agent-workflow")
        .expect("pin the scratch vault author");
    (dir, vault)
}

/// Spawn the server over an in-memory duplex pair and connect a test
/// client — the same `serve()` path the stdio server uses.
async fn spawn_server(
    vault: Vault,
) -> (
    tokio::task::JoinHandle<anyhow::Result<()>>,
    rmcp::service::RunningService<RoleClient, TestClient>,
) {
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

/// One tool call asserting success and returning the structured
/// content (the `mcp_test.rs` idiom: JSON field asserts, never
/// whole-frame string greps).
async fn call_ok(
    client: &Peer<RoleClient>,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args(&arguments)))
        .await
        .expect("tool call must resolve");
    assert!(
        !result.is_error.unwrap_or(false),
        "{tool} must succeed: {}",
        first_text(&result)
    );
    result.structured_content.expect("structured content")
}

/// Read a doc's current version token via the MCP `read` tool.
async fn read_version(client: &Peer<RoleClient>, target: &str) -> String {
    let json = call_ok(client, "read", json!({ "target": target })).await;
    json["version"].as_str().expect("version field").to_string()
}

/// One `edit` call carrying a single typed element op (the gate-2/4
/// shape; a batch is one vocabulary).
async fn edit_element_op(
    client: &Peer<RoleClient>,
    target: &str,
    version: &str,
    op: serde_json::Value,
) -> serde_json::Value {
    call_ok(
        client,
        "edit",
        json!({ "target": target, "expect_version": version, "operations": [op] }),
    )
    .await
}

/// Raw tantivy engine noise that must NEVER ride the wire (the
/// ONE-envelope contract; the banned set matches
/// `concurrent_search_test.rs`).
const BANNED_ENGINE_NOISE: &[&str] = &[
    "tantivy",
    "LockBusy",
    "Lockfile",
    "writer was killed",
    "FileDoesNotExist",
];

/// One structured search: asserts Ok, asserts NO engine noise on the
/// wire, returns the hits array.
async fn search_hits(client: &Peer<RoleClient>, query: &str) -> Vec<serde_json::Value> {
    let result = client
        .call_tool(
            CallToolRequestParams::new("search")
                .with_arguments(args(&json!({"query": query, "limit": 20, "scope": "all"}))),
        )
        .await
        .expect("search must resolve");
    assert!(
        !result.is_error.unwrap_or(false),
        "search `{query}` must succeed: {}",
        first_text(&result)
    );
    let text = first_text(&result);
    for banned in BANNED_ENGINE_NOISE {
        assert!(
            !text.contains(banned),
            "search `{query}` leaked raw engine noise ({banned}) to the wire: {text}"
        );
    }
    let structured = result.structured_content.expect("search is structured");
    structured["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("search `{query}` must return the hits array: {structured}"))
        .clone()
}

/// Create one doc through the MCP `doc_create` tool (the official
/// write path) and return its file stem (the edit/read target).
async fn create_doc(client: &Peer<RoleClient>, title: &str, body: &str) -> String {
    let json = call_ok(
        client,
        "doc_create",
        json!({ "doc_type": "doc", "title": title, "body": body }),
    )
    .await;
    json["path"]
        .as_str()
        .unwrap_or_else(|| panic!("doc_create must return the path: {json}"))
        .rsplit('/')
        .next()
        .expect("file name")
        .trim_end_matches(".md")
        .to_string()
}

// ---------------------------------------------------------------------------
// Gate 1: parallel search fan-out after a write.
// ---------------------------------------------------------------------------

/// Fresh vault → one write → 10 concurrent `search` calls pipelined
/// over the duplex transport (the way MCP clients issue parallel tool
/// calls in one session) → ALL Ok, zero tantivy-class engine noise on
/// the wire, exactly ONE rebuild (the single-flight invariant, read
/// off `nask_core::index::INDEX_BUILD_COUNTS` — never guessed from
/// timing), and `needs_rebuild() == false` after the fan-out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate1_parallel_search_fan_out_single_flight_after_write() -> anyhow::Result<()> {
    let (root, vault) = temp_vault("gate1-fan-out");
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // The fingerprint invalidator: one write (cold vault — no index has
    // ever been built, so the stale path is deterministic for ALL
    // callers).
    create_doc(
        &client,
        "Zebra Quarantine",
        "# Zebra Quarantine\n\nquarantine the zebras before transport\n",
    )
    .await;

    let before = nask_core::index::index_build_count(&vault);

    // 10 pipelined searches, each task carrying its own `Peer` clone —
    // requests share the ONE session. No sleeps: the join provides the
    // synchronization point.
    let mut handles = Vec::with_capacity(10);
    for _ in 0..10 {
        let peer = client.clone();
        handles.push(tokio::spawn(
            async move { search_hits(&peer, "zebra").await },
        ));
    }
    for handle in handles {
        let hits = handle.await.expect("fan-out task must join");
        assert_eq!(
            hits.iter()
                .filter(|hit| hit["title"] == "Zebra Quarantine")
                .count(),
            1,
            "every pipelined search must hit the written doc: {hits:?}"
        );
    }

    assert_eq!(
        nask_core::index::index_build_count(&vault) - before,
        1,
        "exactly ONE rebuild for the whole fan-out (single-flight invariant)"
    );
    assert!(
        !nask_core::index::needs_rebuild(&vault),
        "the single rebuild must have left the index fresh"
    );

    teardown(server_handle, client).await;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 2: `code:`/`links:` member match on multi-value docs.
// ---------------------------------------------------------------------------

/// The member-match repro scripted end-to-end:
/// - a doc with ONE rust fence hits `code:rust`;
/// - after `codeblock_add lang=python`, BOTH `code:rust` and
///   `code:python` hit (the joined-string storage made both miss), and
///   the comma-OR `code:rust,python` hits; an absent language matches
///   nothing (not an error);
/// - a 2-target wikilink doc is found by EACH `links:[[t]]`;
/// - a managed-Comments doc whose comment body carries a fenced yaml
///   block is hit by `code:yaml` — the exact regression from the
///   finding.
#[tokio::test]
async fn gate2_code_and_links_member_match_on_multi_value_docs() -> anyhow::Result<()> {
    let (root, vault) = temp_vault("gate2-member-match");
    let (server_handle, client) = spawn_server(vault).await;

    // Fences: one rust fence → code:rust HIT.
    let polyglot = create_doc(
        &client,
        "Polyglot",
        "# Polyglot\n\n```rust\nfn main() {}\n```\n",
    )
    .await;
    let hits = search_hits(&client, "code:rust").await;
    assert_eq!(
        hits.len(),
        1,
        "code:rust must hit the rust-fence doc: {hits:?}"
    );
    assert_eq!(hits[0]["title"], "Polyglot");

    // codeblock_add lang=python → the multi-value doc member-matches
    // BOTH languages (a single-value equality check misses one of them).
    let version = read_version(&client, &polyglot).await;
    edit_element_op(
        &client,
        &polyglot,
        &version,
        json!({"op": "codeblock_add", "lang": "python", "content": "print('hi')\n"}),
    )
    .await;
    for query in ["code:rust", "code:python", "code:rust,python"] {
        let hits = search_hits(&client, query).await;
        assert_eq!(
            hits.iter().filter(|hit| hit["title"] == "Polyglot").count(),
            1,
            "{query} must member-match the multi-lang doc: {hits:?}"
        );
    }
    let absent = search_hits(&client, "code:go").await;
    assert!(
        absent.iter().all(|hit| hit["title"] != "Polyglot"),
        "an absent language must not match the doc: {absent:?}"
    );

    // Wikilinks: a 2-target doc found by EACH links:[[t]]. The hub
    // carries a real section (an empty body override has none —
    // sections drive the element-op placement); the root `Hub` section
    // is the placement target (the landed roundtrip-test shape).
    create_doc(&client, "Peer Alpha", "").await;
    create_doc(&client, "Beta Page", "").await;
    let hub = create_doc(&client, "Hub", "# Hub\n\nhub notes\n").await;
    let version = read_version(&client, &hub).await;
    edit_element_op(
        &client,
        &hub,
        &version,
        json!({"op": "wikilink_add", "path": ["Hub"], "target": "peer-alpha"}),
    )
    .await;
    let version = read_version(&client, &hub).await;
    edit_element_op(
        &client,
        &hub,
        &version,
        json!({"op": "wikilink_add", "path": ["Hub"], "target": "beta-page"}),
    )
    .await;
    for target in ["peer-alpha", "beta-page"] {
        let hits = search_hits(&client, &format!("links:[[{target}]]")).await;
        assert_eq!(
            hits.iter().filter(|hit| hit["title"] == "Hub").count(),
            1,
            "links:[[{target}]] must member-match the 2-target hub doc: {hits:?}"
        );
    }

    // Managed comments: a fenced block inside a comment body is comment
    // content, so `code:yaml` must hit the doc (the joined-string bug
    // made this exact shape miss). The v2 thread itself carries no fence,
    // so the fence is seeded in the body rather than by the thread
    // serialization.
    let commented = create_doc(&client, "Commented", "").await;
    // The comment write travels through the `comments` tool (the one
    // door for comment content).
    let _ = read_version(&client, &commented).await;
    let added = client
        .call_tool(
            CallToolRequestParams::new("comments").with_arguments(args(&json!({
                "target": commented,
                "op": "add",
                "body": "Please review the migration plan.\n\n```yaml\nkey: value\n```\n",
            }))),
        )
        .await;
    assert!(
        added.is_ok_and(|result| !result.is_error.unwrap_or(false)),
        "the comment body must land"
    );
    let hits = search_hits(&client, "code:yaml").await;
    assert_eq!(
        hits.iter()
            .filter(|hit| hit["title"] == "Commented")
            .count(),
        1,
        "code:yaml must hit the managed-Comments doc: {hits:?}"
    );

    teardown(server_handle, client).await;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 3: splice edit on a lint-dirty doc.
// ---------------------------------------------------------------------------

/// `doc_create` with an MD022-dirty body succeeds (create is not
/// lint-gated), then the blank-line-fix splice edits SUCCEED despite
/// the pre-existing findings (the baseline-diff lint gate tolerates
/// findings it did not introduce — the splice-path deadlock is dead),
/// and the doc ends up lint-clean.
///
/// Fixture shape (each property earned against the real pipeline): the
/// doc keeps every required section (a missing one makes every edit
/// fail the SECTIONS output validation), `## Related` carries a
/// resolvable wikilink (an empty Related section trips the RELATED
/// rule forever) and is born CLEAN because the last body section hosts
/// the managed History block and is protected — every MD022 the edit
/// must fix sits in the unprotected region.
#[tokio::test]
async fn gate3_splice_edit_fixes_lint_dirty_doc() -> anyhow::Result<()> {
    let (root, vault) = temp_vault("gate3-lint-dirty");
    let (server_handle, client) = spawn_server(vault.clone()).await;

    // A sibling doc so the fixture's Related wikilink resolves.
    create_doc(&client, "Peer Alpha", "").await;

    // MD022-dirty body: no blank lines ABOVE the three middle headings
    // (blanks below every heading keep the fix set pure "above" ones).
    let stem = create_doc(
        &client,
        "Dirty body",
        "# Dirty body\n\nintro\n## Summary\n\nsummary\n## Context\n\nctx\n## Details\n\ndet\n\n## Related\n\nSee [[peer-alpha]].\n",
    )
    .await;

    // The dirty baseline: MD022 findings exist and name heading lines.
    let path = root.join(format!("docs/{stem}.md"));
    let rules = nask_core::lint::vault_markdown_rules(&vault);
    let before_text = fs::read_to_string(&path)?;
    let before = nask_core::lint::lint_markdown(&before_text, &rules);
    assert!(
        before.iter().any(|finding| finding.rule == "MD022"),
        "fixture must be MD022-dirty at create time: {before:?}"
    );

    // The read that binds the edit batch (the read→edit contract), and
    // the protected-line map it carries (all:true reveals hidden
    // managed lines, each flagged `protected`).
    let read_json = call_ok(&client, "read", json!({ "target": stem, "all": true })).await;
    let version = read_json["version"].as_str().expect("version").to_string();
    let protected: std::collections::BTreeSet<u64> = read_json["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .filter(|line| line["protected"] == true)
        .filter_map(|line| line["number"].as_u64())
        .collect();

    // The blank-line fixes: each MD022 maps to the gap it wants filled
    // ("above heading" → the heading line; "below heading" → the line
    // after it), deduplicated. Every fix line must be unprotected —
    // the fixture's dirt lives entirely in the editable region.
    let mut fix_lines: Vec<u64> = before
        .iter()
        .filter(|finding| finding.rule == "MD022")
        .map(|finding| {
            let line = finding.line as u64;
            if finding.message.contains("below") {
                line + 1
            } else {
                line
            }
        })
        .collect();
    fix_lines.sort_unstable();
    fix_lines.dedup();
    assert!(!fix_lines.is_empty(), "MD022 findings must name lines");
    for line in &fix_lines {
        assert!(
            !protected.contains(line),
            "fixture bug: fix line {line} is protected managed content"
        );
    }
    let operations: Vec<serde_json::Value> = fix_lines
        .iter()
        .map(|line| json!({"kind": "insert", "range": [line, line], "text": "\n"}))
        .collect();
    let fixed = call_ok(
        &client,
        "edit",
        json!({ "target": stem, "expect_version": version, "operations": operations }),
    )
    .await;
    assert_eq!(
        fixed["changed"], true,
        "the fixing batch must change the doc: {fixed}"
    );

    // The doc is now lint-clean — the same check the edit gate itself
    // applies, run against the file on disk.
    let after_text = fs::read_to_string(&path)?;
    let after = nask_core::lint::lint_markdown(&after_text, &rules);
    assert!(
        after.is_empty(),
        "the blank-line fixes must leave the doc lint-clean: {after:?}"
    );

    teardown(server_handle, client).await;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 4: read→edit→edit token coherence.
// ---------------------------------------------------------------------------

/// Edit from token T succeeds → a SECOND edit with the same T gets the
/// stale-version rejection naming BOTH tokens (the phrasing:
/// "you sent <T>, current is <current>") AND carrying the current
/// token in the envelope's `version` field (the re-read shortcut) →
/// the re-read returns exactly that token → the retry succeeds.
#[tokio::test]
async fn gate4_read_edit_edit_token_coherence() -> anyhow::Result<()> {
    let (root, vault) = temp_vault("gate4-token-chain");
    let (server_handle, client) = spawn_server(vault).await;

    let stem = create_doc(&client, "Token Chain", "").await;
    let first = read_version(&client, &stem).await;

    // Edit 1 from the read token: succeeds and advances the token.
    let after_first = edit_element_op(
        &client,
        &stem,
        &first,
        json!({"op": "codeblock_add", "lang": "rust", "content": "let a = 1;\n"}),
    )
    .await;
    let second = after_first["version"]
        .as_str()
        .expect("version")
        .to_string();
    assert_ne!(second, first, "a successful edit must advance the token");

    // Edit 2 replaying the SAME token: rejected with the stale-version
    // phrasing and the current token both in the message and in the
    // envelope's `version` field.
    let stale = client
        .call_tool(
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": stem, "expect_version": first,
                "operations": [{"op": "codeblock_add", "lang": "rust", "content": "let b = 2;\n"}],
            }))),
        )
        .await
        .expect("stale edit must resolve");
    assert!(
        stale.is_error.unwrap_or(false),
        "replaying a spent token must be rejected: {}",
        first_text(&stale)
    );
    let envelope: serde_json::Value =
        serde_json::from_str(&first_text(&stale)).expect("rejection is the ONE JSON envelope");
    assert_eq!(envelope["applied"], false, "envelope: {envelope}");
    assert_eq!(
        envelope["version"].as_str(),
        Some(second.as_str()),
        "the rejection must carry the CURRENT token for the re-read: {envelope}"
    );
    let spoken = [
        envelope["error"].as_str().unwrap_or_default().to_string(),
        envelope["ops"]
            .as_array()
            .map(|ops| {
                ops.iter()
                    .filter_map(|op| op["reason"].as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default(),
    ]
    .join(" ");
    assert!(
        spoken.contains(&format!("you sent {first}")),
        "the stale-version phrasing must name the CALLER's token: {spoken}"
    );
    assert!(
        spoken.contains(&format!("current is {second}")),
        "the stale-version phrasing must name the CURRENT token: {spoken}"
    );
    assert!(
        spoken.contains("re-read"),
        "the stale rejection must point at the re-read recovery: {spoken}"
    );

    // Re-read: the token the error named is the token the read returns.
    let reread = read_version(&client, &stem).await;
    assert_eq!(
        reread, second,
        "the re-read must return exactly the token the rejection named"
    );

    // Retry with the fresh token: succeeds.
    let retry = edit_element_op(
        &client,
        &stem,
        &reread,
        json!({"op": "codeblock_add", "lang": "python", "content": "print('hi')\n"}),
    )
    .await;
    assert_ne!(
        retry["version"].as_str().expect("version"),
        reread,
        "the retry must advance the token again"
    );

    teardown(server_handle, client).await;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 5: gating preset membership pin.
// ---------------------------------------------------------------------------

/// The EXACT `tools: {preset: safe}` MCP membership: the
/// destructive-deny preset is named `safe`. The destructive router
/// tools (`doc_create`, `doc_import`, `doc_rename`, `edit`, `delete`,
/// `comments`, and `issue_archive`) are removed from `tools/list`; the
/// safe tracker writes (`issue_create`/`issue_update`), the
/// non-destructive `restore`, and the derived-state `reindex` stay,
/// along with every read/search tool. A drift in either direction
/// fails this gate loudly.
#[tokio::test]
async fn gate5_safe_preset_pins_exact_tool_membership() -> anyhow::Result<()> {
    const SAFE_MEMBERSHIP: &[&str] = &[
        "archive_hydrate",
        // `config` read is on the always-enabled floor and `config_set`
        // is non-destructive, so both stay under safe.
        "config",
        "config_set",
        "issue_create",
        "issue_update",
        "list",
        "elements",
        "read",
        "reindex",
        "resource_get",
        "restore",
        "search",
        "validate",
        "vault_info",
    ];

    let (root, vault) = temp_vault("gate5-safe-preset");
    let nask_yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml)?;
    fs::write(&nask_yaml, format!("{existing}tools:\n  preset: safe\n"))?;

    let (server_handle, client) = spawn_server(vault).await;
    let tools = client.list_all_tools().await?;
    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    let mut expected: Vec<&str> = SAFE_MEMBERSHIP.to_vec();
    expected.sort_unstable();
    assert_eq!(
        names, expected,
        "tools/list under preset safe must be EXACTLY the pinned membership"
    );

    teardown(server_handle, client).await;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 6: resources byte-parity.
// ---------------------------------------------------------------------------

/// `resource_get`'s `content` field is byte-identical to what
/// `resources/read` serves for the same URI, across the three static
/// reference URIs the design names — the guarantee the vault guide's
/// corrected wording ("its `content` field is byte-identical") states,
/// pinned here so it stays true.
#[tokio::test]
async fn gate6_resource_get_byte_parity_with_resources_read() -> anyhow::Result<()> {
    let (root, vault) = temp_vault("gate6-resource-parity");
    let (server_handle, client) = spawn_server(vault).await;

    for uri in [
        "nask://guide",
        "nask://reference/query-dsl",
        "nask://reference/doc-types",
    ] {
        let tool_json = call_ok(&client, "resource_get", json!({ "uri": uri })).await;
        assert_eq!(
            tool_json["uri"].as_str(),
            Some(uri),
            "resource_get echoes the URI verbatim: {tool_json}"
        );
        let via_tool = tool_json["content"].as_str().unwrap_or_else(|| {
            panic!("resource_get {uri} must carry the content field: {tool_json}")
        });

        let read = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await
            .unwrap_or_else(|error| panic!("resources/read {uri} must resolve: {error}"));
        let via_protocol = match &read.contents[0] {
            ResourceContents::TextResourceContents { text, .. } => text.clone(),
            other => panic!("resources/read {uri} must return text content: {other:?}"),
        };

        assert_eq!(
            via_tool, via_protocol,
            "`resource_get` content must be byte-identical to the `resources/read` body for {uri}"
        );
    }

    teardown(server_handle, client).await;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}
