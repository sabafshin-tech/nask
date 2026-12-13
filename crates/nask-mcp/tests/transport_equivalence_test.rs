// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Cross-transport behavioral equivalence: the SAME mutation applied
//! through the CLI binary and
//! through the MCP tool must leave the vault byte-identical — modulo
//! wall-clock stamps (RFC3339) and random issue ids, which the normalizer
//! masks — and with equivalent derived state (History/archive records).
//!
//! Representative op set (create / edit / fold / link / archive): doc
//! create, issue create, splice edit, wikilink fold op, and
//! close-with-archive. Each test sets up identical fixtures in two
//! vaults, applies the mutation once per transport, and compares the
//! whole `docs/` + `issues/` trees.
//!
//! The CLI binary is located via `CARGO_BIN_EXE_nask` when Cargo sets
//! it, falling back to the workspace `target/<profile>/nask` paths (the
//! workspace test gate builds all bins before running any test target).
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nask_core::vault::Vault;
use nask_mcp::NaskServer;
use rmcp::{ClientHandler, ServiceExt, model::CallToolRequestParams};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// CLI helpers
// ---------------------------------------------------------------------------

/// The `nask` CLI binary path.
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

/// Run the CLI in `vault` expecting a refusal: `(exit code, stderr)`.
fn run_cli_raw(vault: &Path, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(nask_bin())
        .current_dir(vault)
        .args(args)
        .output()
        .expect("spawn nask binary");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Run the CLI in `vault`, optionally feeding stdin; returns stdout.
fn run_cli(vault: &Path, args: &[&str], stdin: Option<&str>) -> String {
    let mut command = Command::new(nask_bin());
    command.current_dir(vault).args(args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask binary");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("stdin piped")
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    let output = child.wait_with_output().expect("nask binary runs");
    assert!(
        output.status.success(),
        "nask {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout utf8")
}

// ---------------------------------------------------------------------------
// MCP helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct TestClient;

impl ClientHandler for TestClient {}

type Client = rmcp::service::RunningService<rmcp::RoleClient, TestClient>;

/// Spawn the MCP server over an in-memory duplex (same shape as
/// `mcp_test.rs::spawn_server`).
async fn spawn(vault: Vault) -> (tokio::task::JoinHandle<anyhow::Result<()>>, Client) {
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

/// Hard 30 s ceiling on one tool call (same guard as `mcp_test.rs`).
async fn bounded_call(
    phase: &str,
    client: &Client,
    params: CallToolRequestParams,
) -> anyhow::Result<rmcp::model::CallToolResult> {
    tokio::time::timeout(std::time::Duration::from_secs(30), client.call_tool(params))
        .await
        .map_err(|_| anyhow::anyhow!("timed out after 30s in {phase}: stranded tool call"))?
        .map_err(|error| anyhow::anyhow!("tool call errored in {phase}: {error}"))
}

/// Structured content of a successful tool call, asserted non-error.
async fn call_ok(
    phase: &str,
    client: &Client,
    name: &'static str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let result = bounded_call(
        phase,
        client,
        CallToolRequestParams::new(name)
            .with_arguments(arguments.as_object().expect("arguments object").clone()),
    )
    .await?;
    assert!(
        !result.is_error.unwrap_or(false),
        "{phase} failed: {}",
        first_text(&result)
    );
    Ok(result.structured_content.expect("structured content"))
}

fn first_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(rmcp::model::ContentBlock::as_text)
        .map_or_default(|text| text.text.clone())
}

// ---------------------------------------------------------------------------
// Vault fixtures + comparability
// ---------------------------------------------------------------------------

/// Two identical vaults: `cli_vault` gets the CLI mutations, `mcp_vault`
/// the MCP ones.
struct Pair {
    cli_vault: PathBuf,
    mcp_vault: PathBuf,
}

impl Pair {
    fn new(name: &str) -> Self {
        Self {
            cli_vault: temp_vault(&format!("{name}-cli")),
            mcp_vault: temp_vault(&format!("{name}-mcp")),
        }
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.cli_vault);
        let _ = fs::remove_dir_all(&self.mcp_vault);
    }
}

fn temp_vault(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-equivalence-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    Vault::init(&dir, "TEST").expect("vault init");
    nask_core::test_support::set_vault_author(&dir, "equivalence-tester")
        .expect("pin the scratch vault author");
    dir
}

/// Mask wall-clock stamps and random issue ids so two transport flows
/// over identical inputs become byte-comparable:
/// - RFC3339 second-precision stamps → `<TS>` (created/updated fields,
///   History/Comments bullets, archive records).
/// - Issue ids `TEST-xxxx` → `TEST-<ID>` (id derivation is salted; the
///   slug derived from the title is stable and survives).
fn normalize(text: &str) -> String {
    fn rfc3339_at(bytes: &[u8]) -> bool {
        if bytes.len() < 20 {
            return false;
        }
        let stamp = &bytes[..20];
        stamp[4] == b'-'
            && stamp[7] == b'-'
            && stamp[10] == b'T'
            && stamp[13] == b':'
            && stamp[16] == b':'
            && stamp[19] == b'Z'
            && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
                .iter()
                .all(|i| stamp[*i].is_ascii_digit())
    }

    fn sha256_at(bytes: &[u8]) -> bool {
        bytes.len() >= 71
            && bytes.starts_with(b"sha256:")
            && bytes[7..71].iter().all(u8::is_ascii_hexdigit)
    }

    fn issue_id_at(rest: &str) -> bool {
        let bytes = rest.as_bytes();
        bytes.len() >= 6 && rest.starts_with("TEST-") && bytes[5].is_ascii_alphanumeric()
    }

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if rfc3339_at(rest.as_bytes()) {
            out.push_str("<TS>");
            rest = &rest[20..];
        } else if sha256_at(rest.as_bytes()) {
            // The archive record's canonical-line hash is computed over
            // the RAW line (which carries the random id), so the hashes
            // of normalized-equal records differ — mask the token. The
            // rest of the record is compared verbatim.
            out.push_str("sha256:<HASH>");
            rest = &rest[71..];
        } else if issue_id_at(rest) {
            // Consume the full base36 id run (issue ids are 4 chars,
            // doc ids 6 — the width is not fixed; base36 is [0-9a-z]).
            let len = rest[5..]
                .bytes()
                .take_while(u8::is_ascii_alphanumeric)
                .count()
                + 5;
            out.push_str("TEST-<ID>");
            rest = &rest[len..];
        } else {
            let ch = rest.chars().next().expect("non-empty string");
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

/// Collect every file under `docs/` and `issues/` in both vaults as
/// `{normalized rel path → normalized content}` and compare. A
/// mismatch fails with the offending path and a bounded diff.
fn assert_trees_equivalent(pair: &Pair, phase: &str) {
    let tree_of = |root: &Path| -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        for dir in ["docs", "issues"] {
            walk_tree(&root.join(dir), dir, &mut files);
        }
        files
    };
    let cli_tree = tree_of(&pair.cli_vault);
    let mcp_tree = tree_of(&pair.mcp_vault);
    assert_eq!(
        cli_tree.keys().collect::<Vec<_>>(),
        mcp_tree.keys().collect::<Vec<_>>(),
        "{phase}: the two transports produced different file sets\n\
         cli-only: {:?}\nmcp-only: {:?}",
        cli_tree
            .keys()
            .filter(|key| !mcp_tree.contains_key(*key))
            .collect::<Vec<_>>(),
        mcp_tree
            .keys()
            .filter(|key| !cli_tree.contains_key(*key))
            .collect::<Vec<_>>(),
    );
    for (path, cli_text) in &cli_tree {
        let mcp_text = &mcp_tree[path];
        if cli_text != mcp_text {
            let cli_lines: Vec<&str> = cli_text.lines().collect();
            let mcp_lines: Vec<&str> = mcp_text.lines().collect();
            let diff: Vec<String> = cli_lines
                .iter()
                .zip(mcp_lines.iter())
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .take(5)
                .map(|(i, (a, b))| format!("  line {}: {a:?} != {b:?}", i + 1))
                .collect();
            panic!(
                "{phase}: {path} diverges between transports\n{}",
                diff.join("\n")
            );
        }
    }
}

fn walk_tree(dir: &Path, prefix: &str, files: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let rel = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if path.is_dir() {
            walk_tree(&path, &rel, files);
        } else {
            let text = fs::read_to_string(&path).unwrap_or_default();
            files.insert(normalize(&rel), normalize(&text));
        }
    }
}

/// The version token of `target` via the CLI `read --json` face.
fn cli_version(vault: &Path, target: &str) -> String {
    let stdout = run_cli(vault, &["read", "--json", target], None);
    let value: Value = serde_json::from_str(&stdout).expect("read --json output");
    value["version"]
        .as_str()
        .expect("version token")
        .to_string()
}

/// The version token of `target` via the MCP `read` tool.
async fn mcp_version(client: &Client, target: &str) -> anyhow::Result<String> {
    let json = call_ok("mcp_version", client, "read", json!({"target": target})).await?;
    Ok(json["version"].as_str().expect("version token").to_string())
}

/// The issue id created in a vault (CLI create prints `<id> <title>`).
fn cli_issue_id(vault: &Path) -> String {
    let stdout = run_cli(vault, &["issue", "list", "--json"], None);
    let value: Value = serde_json::from_str(&stdout).expect("issue list --json");
    value["issues"][0]["id"]
        .as_str()
        .expect("issue id")
        .to_string()
}

// ---------------------------------------------------------------------------
// Equivalence: create
// ---------------------------------------------------------------------------

#[tokio::test]
async fn doc_create_is_byte_identical_across_transports() {
    let pair = Pair::new("doc-create");
    let body = "Shared body text.\n";

    run_cli(
        &pair.cli_vault,
        &[
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Equivalence Doc",
            "--body-file",
            "-",
        ],
        Some(body),
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    call_ok(
        "doc_create",
        &client,
        "doc_create",
        json!({"doc_type": "doc", "title": "Equivalence Doc", "body": body}),
    )
    .await
    .expect("mcp doc_create");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "doc_create");
}

#[tokio::test]
async fn doc_create_path_is_byte_identical_across_transports() {
    let pair = Pair::new("doc-create-path");

    run_cli(
        &pair.cli_vault,
        &[
            "doc",
            "create",
            "--type",
            "raw",
            "--title",
            "Agent guide",
            "--path",
            "AGENTS.md",
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    call_ok(
        "doc_create_path",
        &client,
        "doc_create",
        json!({"doc_type": "raw", "title": "Agent guide", "path": "AGENTS.md"}),
    )
    .await
    .expect("mcp doc_create");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "doc_create path");

    // The destination and the register record sit outside the content
    // trees, so the tree comparison never sees them.
    let cli_file = fs::read_to_string(pair.cli_vault.join("AGENTS.md")).expect("cli destination");
    let mcp_file = fs::read_to_string(pair.mcp_vault.join("AGENTS.md")).expect("mcp destination");
    assert_eq!(cli_file, mcp_file, "the registered file is byte-identical");

    let cli_config =
        fs::read_to_string(pair.cli_vault.join(".nask/nask.yaml")).expect("cli config");
    let mcp_config =
        fs::read_to_string(pair.mcp_vault.join(".nask/nask.yaml")).expect("mcp config");
    assert_eq!(
        cli_config, mcp_config,
        "the register record is byte-identical"
    );
}

#[tokio::test]
async fn issue_create_is_byte_identical_across_transports() {
    let pair = Pair::new("issue-create");

    run_cli(
        &pair.cli_vault,
        &[
            "issue",
            "create",
            "--title",
            "Equivalence Issue",
            "--priority",
            "Medium",
            "--label",
            "bug",
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    call_ok(
        "issue_create",
        &client,
        "issue_create",
        json!({"title": "Equivalence Issue", "priority": "Medium", "label": ["bug"]}),
    )
    .await
    .expect("mcp issue_create");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "issue_create");
}

// ---------------------------------------------------------------------------
// Equivalence: edit (splice)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn edit_splice_is_byte_identical_across_transports() {
    let pair = Pair::new("edit-splice");
    // Identical setup in both vaults via the CLI (the body satisfies
    // the `doc` type's required `## Summary` section so the edit's
    // output gate passes).
    for vault in [&pair.cli_vault, &pair.mcp_vault] {
        run_cli(
            vault,
            &[
                "doc",
                "create",
                "--type",
                "doc",
                "--title",
                "Spliced Doc",
                "--body-file",
                "-",
            ],
            Some(
                "## Summary\n\nShared body text.\n\n## Context\n\nNeeded for the record.\n\n## Details\n\nThe note.\n\n## Open questions\n\n- None yet.\n\n## Related\n",
            ),
        );
    }

    // Same splice op, JSON-identical, through each transport.
    let line = body_line_index(&pair.cli_vault, "spliced-doc.md", "Shared body text.");
    let operations =
        json!([{ "kind": "update", "range": [line, line], "text": "Updated body text." }]);
    let operations_cli = serde_json::to_string(&operations).expect("operations json");

    let cli_token = cli_version(&pair.cli_vault, "spliced-doc");
    run_cli(
        &pair.cli_vault,
        &[
            "edit",
            "spliced-doc",
            "--expect-version",
            &cli_token,
            "--batch",
            "-",
        ],
        Some(&operations_cli),
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let token = mcp_version(&client, "spliced-doc")
        .await
        .expect("mcp token");
    call_ok(
        "edit_splice",
        &client,
        "edit",
        json!({
            "target": "spliced-doc",
            "expect_version": token,
            "operations": operations,
        }),
    )
    .await
    .expect("mcp edit");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "edit_splice");
}

/// Resolve a docs-tree file by name wherever its type's placement puts it.
fn docs_path(vault: &Path, name: &str) -> PathBuf {
    fn walk(dir: &Path, target: &str, found: &mut Option<PathBuf>) {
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
    let mut found = None;
    walk(&vault.join("docs"), name, &mut found);
    found.unwrap_or_else(|| vault.join("docs").join(name))
}

/// 1-based line index of the first line containing `needle` in the doc
/// file (both vaults share the same layout, so one index serves both).
fn body_line_index(vault: &Path, file_name: &str, needle: &str) -> usize {
    let text = fs::read_to_string(docs_path(vault, file_name)).expect("doc file exists");
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .expect("needle line found")
}

// ---------------------------------------------------------------------------
// Equivalence: fold/link (related_add, the ## Related trio)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn related_add_is_byte_identical_across_transports() {
    let pair = Pair::new("related-add");
    // Identical setup: one doc + one issue via the CLI in both vaults.
    for vault in [&pair.cli_vault, &pair.mcp_vault] {
        run_cli(
            vault,
            &[
                "doc",
                "create",
                "--type",
                "doc",
                "--title",
                "Linked Doc",
                "--body-file",
                "-",
            ],
            Some("Body.\n"),
        );
        run_cli(vault, &["issue", "create", "--title", "Linked Issue"], None);
    }
    let cli_issue = cli_issue_id(&pair.cli_vault);

    // Same fold op through each transport (lands in ## Related).
    let token = cli_version(&pair.cli_vault, "linked-doc");
    run_cli(
        &pair.cli_vault,
        &[
            "doc",
            "related",
            "add",
            "linked-doc",
            "--expect-version",
            &token,
            "--issue",
            &cli_issue,
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_issue = cli_issue_id(&pair.mcp_vault);
    let token = mcp_version(&client, "linked-doc").await.expect("mcp token");
    call_ok(
        "related_add",
        &client,
        "edit",
        json!({
            "target": "linked-doc",
            "expect_version": token,
            "operations": [{ "op": "related_add", "issue": mcp_issue }],
        }),
    )
    .await
    .expect("mcp related_add");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "related_add");
}

// ---------------------------------------------------------------------------
// Equivalence: body-content family on issue targets (section_add)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn section_add_on_issue_is_byte_identical_across_transports() {
    let pair = Pair::new("section-add-issue");
    // Identical setup in both vaults: one live issue with sibling
    // sections in the body.
    for vault in [&pair.cli_vault, &pair.mcp_vault] {
        run_cli(
            vault,
            &[
                "issue",
                "create",
                "--title",
                "Content Issue",
                "--body-file",
                "-",
            ],
            Some("## Context\n\nintro\n\n## Acceptance\n\n- [ ] pending\n"),
        );
    }
    let cli_issue = cli_issue_id(&pair.cli_vault);

    // Same section add through each transport (the CLI porcelain and the
    // MCP element op desugar to one core seam).
    let token = cli_version(&pair.cli_vault, &cli_issue);
    run_cli(
        &pair.cli_vault,
        &[
            "doc",
            "section",
            "add",
            &cli_issue,
            "--expect-version",
            &token,
            "--position",
            "end",
            "--content",
            "-",
        ],
        Some("## Added\n\nnew\n"),
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_issue = cli_issue_id(&pair.mcp_vault);
    let token = mcp_version(&client, &mcp_issue).await.expect("mcp token");
    call_ok(
        "section_add",
        &client,
        "edit",
        json!({
            "target": mcp_issue,
            "expect_version": token,
            "operations": [{
                "op": "section_add",
                "content": "## Added\n\nnew\n",
                "position": "end",
            }],
        }),
    )
    .await
    .expect("mcp section_add");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "section_add_issue");
}

// ---------------------------------------------------------------------------
// Equivalence: link family on issue targets (link_add)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn link_add_on_issue_is_byte_identical_across_transports() {
    let pair = Pair::new("link-add-issue");
    // Identical setup in both vaults: one live issue with a body section
    // and one peer doc to link to.
    for vault in [&pair.cli_vault, &pair.mcp_vault] {
        run_cli(
            vault,
            &[
                "issue",
                "create",
                "--title",
                "Link Issue",
                "--body-file",
                "-",
            ],
            Some("## Notes\n\nnotes\n"),
        );
        run_cli(
            vault,
            &[
                "doc",
                "create",
                "--type",
                "doc",
                "--title",
                "Peer",
                "--body-file",
                "-",
            ],
            Some("Body.\n"),
        );
    }
    let cli_issue = cli_issue_id(&pair.cli_vault);

    // Same link add through each transport.
    let token = cli_version(&pair.cli_vault, &cli_issue);
    run_cli(
        &pair.cli_vault,
        &[
            "doc",
            "link",
            "add",
            "--expect-version",
            &token,
            "--label",
            "Peer",
            "--uri",
            "docs/knowledge/peer.md",
            &cli_issue,
            "Notes",
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_issue = cli_issue_id(&pair.mcp_vault);
    let token = mcp_version(&client, &mcp_issue).await.expect("mcp token");
    call_ok(
        "link_add",
        &client,
        "edit",
        json!({
            "target": mcp_issue,
            "expect_version": token,
            "operations": [{
                "op": "link_add",
                "label": "Peer",
                "uri": "docs/knowledge/peer.md",
                "path": ["Notes"],
            }],
        }),
    )
    .await
    .expect("mcp link_add");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "link_add_issue");
}

// ---------------------------------------------------------------------------
// Equivalence: archive (close)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn issue_close_archives_equivalently_across_transports() {
    let pair = Pair::new("issue-close");
    // Identical setup: one issue via the CLI in both vaults.
    for vault in [&pair.cli_vault, &pair.mcp_vault] {
        run_cli(
            vault,
            &["issue", "create", "--title", "Closeable Issue"],
            None,
        );
    }

    let cli_id = cli_issue_id(&pair.cli_vault);
    let token = cli_version(&pair.cli_vault, &cli_id);
    // The simple default closes from the done-adjacent in_progress.
    run_cli(
        &pair.cli_vault,
        &[
            "issue",
            "update",
            &cli_id,
            "--status",
            "in_progress",
            "--expect-version",
            &token,
        ],
        None,
    );
    let token = cli_version(&pair.cli_vault, &cli_id);
    run_cli(
        &pair.cli_vault,
        &[
            "issue",
            "update",
            &cli_id,
            "--close",
            "done",
            "--expect-version",
            &token,
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_id = cli_issue_id(&pair.mcp_vault);
    let token = mcp_version(&client, &mcp_id).await.expect("mcp token");
    call_ok(
        "issue_close_in_progress",
        &client,
        "issue_update",
        json!({"id": mcp_id, "expect_version": token, "status": "in_progress"}),
    )
    .await
    .expect("mcp move to in_progress");
    let token = mcp_version(&client, &mcp_id)
        .await
        .expect("mcp token after move");
    call_ok(
        "issue_close",
        &client,
        "issue_update",
        json!({"id": mcp_id, "expect_version": token, "close": "done"}),
    )
    .await
    .expect("mcp close");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "issue_close");
}

/// Policy lock: the issue listing surfaces are equivalent
/// across transports — both serve the LIVE markdown set and both exclude
/// compacted archive records; the archived issue stays addressable by id
/// through `read` (the archive operator surface owns archived listing).
#[tokio::test]
async fn issue_listing_scope_is_equivalent_across_transports() -> anyhow::Result<()> {
    let root = temp_vault("listing-scope");
    run_cli(&root, &["issue", "create", "--title", "Live one"], None);
    run_cli(&root, &["issue", "create", "--title", "Archived one"], None);

    // Close the second issue: its markdown compacts into the archive.
    let stdout = run_cli(&root, &["issue", "list", "--json"], None);
    let value: Value = serde_json::from_str(&stdout)?;
    let archived_id = value["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .find(|issue| issue["title"] == "Archived one")
        .and_then(|issue| issue["id"].as_str())
        .expect("archived id")
        .to_string();
    let token = cli_version(&root, &archived_id);
    run_cli(
        &root,
        &[
            "issue",
            "update",
            &archived_id,
            "--expect-version",
            &token,
            "--status",
            "in_progress",
        ],
        None,
    );
    let token = cli_version(&root, &archived_id);
    run_cli(
        &root,
        &[
            "issue",
            "update",
            &archived_id,
            "--expect-version",
            &token,
            "--close",
            "done",
        ],
        None,
    );

    // CLI listing: the live markdown set only.
    let cli_list = run_cli(&root, &["issue", "list", "--json"], None);
    let cli_value: Value = serde_json::from_str(&cli_list)?;
    let cli_titles: Vec<String> = cli_value["issues"]
        .as_array()
        .expect("cli issues array")
        .iter()
        .map(|issue| issue["title"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(cli_titles, vec!["Live one"], "CLI lists the live set only");

    // MCP listing on the SAME vault: the same set (scope equivalence).
    let (server_handle, client) = spawn(Vault::discover(&root)?).await;
    let mcp_list = call_ok("mcp list", &client, "list", json!({"kind": "issue"})).await?;
    let mcp_titles: Vec<String> = mcp_list["issues"]
        .as_array()
        .expect("mcp issues array")
        .iter()
        .map(|issue| issue["title"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        mcp_titles, cli_titles,
        "both transports serve the same live set"
    );

    // The compacted record stays addressable by id on both transports.
    let cli_read = run_cli(&root, &["read", "--json", &archived_id], None);
    let cli_read_value: Value = serde_json::from_str(&cli_read)?;
    assert_eq!(cli_read_value["target"], "archived");
    let mcp_read = call_ok(
        "mcp read archived",
        &client,
        "read",
        json!({"target": archived_id}),
    )
    .await?;
    assert_eq!(mcp_read["target"], "archived");
    teardown(server_handle, client).await;

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

/// `tools: deny: [read, doc_create]` rejects the same capability on both
/// transports — the CLI exits 2 with the gating message and never
/// executes; MCP refuses the call with the same gating wording (no
/// longer a bare "unknown tool"). Gating is a boundary on both sides of
/// the parity contract.
#[tokio::test]
async fn gating_rejects_the_same_disabled_capability_on_both_transports() -> anyhow::Result<()> {
    let root = temp_vault("gating-parity");
    let yaml = root.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&yaml)?;
    fs::write(
        &yaml,
        format!("{existing}\ntools:\n  deny: [read, doc_create]\n"),
    )?;

    // CLI: the gated leaf rejects at the parsed path, before executing.
    let (code, stderr) = run_cli_raw(
        &root,
        &["doc", "create", "--type", "doc", "--title", "Nope"],
    );
    assert_eq!(code, Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains("disabled by the vault's tools config"),
        "the CLI names the gate: {stderr}"
    );
    assert!(
        !root.join("docs/nope.md").exists(),
        "the gated CLI command never executed"
    );

    // MCP: the same vault and capability refuse with the same gating
    // wording (the server returns the protocol-level invalid-params
    // error, its gating envelope for a disabled tool).
    let (server_handle, client) = spawn(Vault::discover(&root)?).await;
    let denied = bounded_call(
        "gated doc_create",
        &client,
        CallToolRequestParams::new("doc_create")
            .with_arguments(args(&json!({"doc_type": "doc", "title": "Nope"}))),
    )
    .await;
    let message = denied.expect_err("gated tool must reject").to_string();
    assert!(
        message.contains("disabled by the vault's tools config") && message.contains("doc_create"),
        "MCP names the gate and the tool: {message}"
    );
    let denied_read = bounded_call(
        "gated read",
        &client,
        CallToolRequestParams::new("read").with_arguments(args(&json!({"target": "whatever"}))),
    )
    .await;
    assert!(
        denied_read
            .expect_err("gated read must reject")
            .to_string()
            .contains("disabled by the vault's tools config")
    );
    teardown(server_handle, client).await;

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

/// Shorthand for a tool-call argument object.
fn args(value: &Value) -> serde_json::Map<String, Value> {
    value.as_object().expect("arguments object").clone()
}

// ---------------------------------------------------------------------------
// Policy equivalence: the per-class matrix on both transports
// ---------------------------------------------------------------------------
//
// The policy matrix (`nask_api::policy`) is the single source of truth for
// the guard classes. This section is its BEHAVIOURAL half: the same
// class scenarios are driven through the CLI binary and the MCP server,
// and both transports must produce the same class, the same current token
// in the rejection, the same named recovery, and identical vault bytes.
//
// Scenarios, one per class family:
// - mandatory, missing token  → typed `precondition_required`;
// - mandatory, stale token    → typed `precondition_failed` + current token;
// - token-optional, no token → applies on both transports;
// - anchor-only opt-out, no token → applies on both transports;
// - anchor-only opt-out, miss → same named recovery, zero bytes;
// - read-only, no token path  → the same read output (no class).

/// A doc fixture with one unique anchor line, satisfying the `doc` type's
/// required sections. Written identically into both vaults.
const POLICY_DOC: &str = "## Summary\n\npolicy anchor line\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Open questions\n\n- none\n\n## Related\n";

/// Create the shared fixture in both vaults via the CLI (identical bytes).
fn policy_pair(name: &str) -> Pair {
    let pair = Pair::new(name);
    for vault in [&pair.cli_vault, &pair.mcp_vault] {
        run_cli(
            vault,
            &[
                "doc",
                "create",
                "--type",
                "doc",
                "--title",
                "Policy Doc",
                "--body-file",
                "-",
            ],
            Some(POLICY_DOC),
        );
    }
    pair
}

/// The doc path in a CLI vault.
fn policy_doc_path(vault: &Path) -> PathBuf {
    docs_path(vault, "policy-doc.md")
}

/// The version token of the policy fixture via the CLI `read` face — the
/// CLI-side expected current token (the vault's own bytes).
fn policy_cli_version(vault: &Path) -> String {
    let stdout = run_cli(vault, &["read", "--json", "policy-doc"], None);
    let value: Value = serde_json::from_str(&stdout).expect("read --json");
    value["version"]
        .as_str()
        .expect("version token")
        .to_string()
}

/// Run a CLI policy scenario expecting the rejection exit code; returns
/// the parsed `--json` envelope, the captured stderr (the telemetry
/// event channel), and the vault bytes before/after.
/// `stdin` feeds a `--batch -` payload when the scenario needs one.
fn cli_policy_rejection(
    vault: &Path,
    args: &[&str],
    stdin: Option<&str>,
) -> (Value, String, Vec<u8>, Vec<u8>) {
    let doc_path = policy_doc_path(vault);
    let before = fs::read(&doc_path).expect("fixture exists before");
    let mut command = Command::new(nask_bin());
    command.current_dir(vault).args(args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask binary");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("stdin piped")
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    let output = child.wait_with_output().expect("nask binary runs");
    assert_eq!(
        output.status.code(),
        Some(2),
        "the scenario must reject with the error exit code: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout))
        .expect("the CLI --json envelope parses");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let after = fs::read(&doc_path).expect("fixture exists after");
    (envelope, stderr, before, after)
}

/// The bounded `class` token of the `editToolOutcome` telemetry event on
/// a captured stderr stream — the CLI transport's class evidence (the
/// rejection envelope itself does not serialize the class; the event is
/// the class carrier on both transports).
fn telemetry_class(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["event"] == "editToolOutcome")
        .and_then(|event| event["class"].as_str().map(str::to_string))
}

/// Drive an MCP `edit` scenario expecting a rejection; returns the parsed
/// envelope and the vault bytes before/after.
async fn mcp_policy_rejection(
    client: &Client,
    vault: &Path,
    target: &str,
    arguments: Value,
) -> (Value, Vec<u8>, Vec<u8>) {
    let doc_path = policy_doc_path(vault);
    let before = fs::read(&doc_path).expect("fixture exists before");
    let result = bounded_call(
        "policy rejection",
        client,
        CallToolRequestParams::new("edit")
            .with_arguments(arguments.as_object().expect("arguments object").clone()),
    )
    .await
    .expect("the tool call reaches the server");
    assert!(
        result.is_error.unwrap_or(false),
        "the scenario must reject on the MCP transport: {}",
        first_text(&result)
    );
    let envelope: Value =
        serde_json::from_str(&first_text(&result)).expect("the ONE envelope parses as JSON");
    let after = fs::read(&doc_path).expect("fixture exists after");
    let _ = target;
    (envelope, before, after)
}

/// Whether an envelope names a read recovery.
fn envelope_names_recovery(envelope: &Value) -> bool {
    let text = envelope.to_string();
    text.contains("re-read") || text.contains("read the target")
}

/// Mandatory class, MISSING token: both transports produce the typed
/// `precondition_required` class, the same named recovery, and zero
/// writes.
#[tokio::test]
async fn policy_mandatory_missing_token_is_the_required_class_on_both_transports() {
    let pair = policy_pair("policy-required");

    let cli_line = body_line_index(&pair.cli_vault, "policy-doc.md", "context");
    let cli_batch = serde_json::to_string(&json!([{
        "kind": "update",
        "range": [cli_line, cli_line],
        "text": "context"
    }]))
    .expect("batch json");
    let (cli_envelope, cli_stderr, cli_before, cli_after) = cli_policy_rejection(
        &pair.cli_vault,
        &[
            "edit",
            "policy-doc",
            "--expect-version",
            "",
            "--json",
            "--batch",
            "-",
        ],
        Some(&cli_batch),
    );
    assert_eq!(
        telemetry_class(&cli_stderr).as_deref(),
        Some("precondition_required"),
        "the CLI telemetry event carries the typed class: {cli_stderr}"
    );
    assert_eq!(cli_before, cli_after, "the CLI rejection writes zero bytes");

    let required_before = nask_core::telemetry::class_required_count();
    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_line = body_line_index(&pair.mcp_vault, "policy-doc.md", "context");
    let (mcp_envelope, mcp_before, mcp_after) = mcp_policy_rejection(
        &client,
        &pair.mcp_vault,
        "policy-doc",
        json!({
            "target": "policy-doc",
            "operations": [{"kind": "update", "range": [mcp_line, mcp_line], "text": "context"}],
        }),
    )
    .await;
    teardown(server_handle, client).await;
    let required_after = nask_core::telemetry::class_required_count();

    assert!(
        required_after > required_before,
        "the MCP rejection bumped the shared `precondition_required` counter \
         ({required_before} -> {required_after}) — the same class the CLI event names"
    );
    assert_eq!(mcp_before, mcp_after, "the MCP rejection writes zero bytes");
    assert_eq!(cli_envelope["applied"], mcp_envelope["applied"]);
    assert!(
        envelope_names_recovery(&cli_envelope) && envelope_names_recovery(&mcp_envelope),
        "both rejections name the recovery: CLI {cli_envelope} / MCP {mcp_envelope}"
    );
}

/// Mandatory class, STALE token: both transports produce the typed
/// `precondition_failed` class carrying the CURRENT token, and zero
/// writes.
#[tokio::test]
async fn policy_mandatory_stale_token_is_the_failed_class_with_the_current_token() {
    let pair = policy_pair("policy-stale");
    let cli_current = policy_cli_version(&pair.cli_vault);

    let cli_line = body_line_index(&pair.cli_vault, "policy-doc.md", "context");
    let cli_batch = serde_json::to_string(&json!([{
        "kind": "update",
        "range": [cli_line, cli_line],
        "text": "context"
    }]))
    .expect("batch json");
    let (cli_envelope, cli_stderr, cli_before, cli_after) = cli_policy_rejection(
        &pair.cli_vault,
        &[
            "edit",
            "policy-doc",
            "--expect-version",
            "sha256:stale",
            "--json",
            "--batch",
            "-",
        ],
        Some(&cli_batch),
    );
    assert_eq!(
        telemetry_class(&cli_stderr).as_deref(),
        Some("precondition_failed"),
        "the CLI telemetry event carries the typed class: {cli_stderr}"
    );
    assert_eq!(
        cli_envelope["version"],
        Value::String(cli_current.clone()),
        "the CLI rejection carries the current token: {cli_envelope}"
    );
    assert_eq!(cli_before, cli_after, "zero bytes on the CLI transport");

    let failed_before = nask_core::telemetry::class_failed_count();
    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_current = mcp_version(&client, "policy-doc").await.expect("mcp token");
    let mcp_line = body_line_index(&pair.mcp_vault, "policy-doc.md", "context");
    let (mcp_envelope, mcp_before, mcp_after) = mcp_policy_rejection(
        &client,
        &pair.mcp_vault,
        "policy-doc",
        json!({
            "target": "policy-doc",
            "expect_version": "sha256:stale",
            "operations": [{"kind": "update", "range": [mcp_line, mcp_line], "text": "context"}],
        }),
    )
    .await;
    teardown(server_handle, client).await;
    let failed_after = nask_core::telemetry::class_failed_count();

    assert!(
        failed_after > failed_before,
        "the MCP rejection bumped the shared `precondition_failed` counter \
         ({failed_before} -> {failed_after}) — the same class the CLI event names"
    );
    assert_eq!(
        mcp_envelope["version"],
        Value::String(mcp_current.clone()),
        "the MCP rejection carries the current token: {mcp_envelope}"
    );
    assert_eq!(mcp_before, mcp_after, "zero bytes on the MCP transport");
}

/// Token-optional, NO token: the append class applies on both
/// transports (CLI `doc comment add` ⇄ MCP `comments {op: add}`), and
/// the resulting vaults are equivalent.
#[tokio::test]
async fn policy_token_optional_append_applies_without_a_token_on_both_transports() {
    let pair = policy_pair("policy-relaxed");

    run_cli(
        &pair.cli_vault,
        &[
            "doc",
            "comment",
            "add",
            "policy-doc",
            "--body",
            "relaxed comment",
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    call_ok(
        "relaxed comments add",
        &client,
        "comments",
        json!({
            "target": "policy-doc",
            "op": "add",
            "body": "relaxed comment",
        }),
    )
    .await
    .expect("the tokenless relaxed append applies on MCP");
    teardown(server_handle, client).await;

    assert_trees_equivalent(&pair, "policy_token_optional");
}

/// The comment listing window is equivalent across transports: on one
/// shared vault, the same `limit`/`offset` window serves the same index
/// entries through the CLI and the comments tool, a past-end window is
/// an empty page on both, and `limit 0` rejects loudly on both.
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: fixture, full index, windowed page, past-end page, and the two \
              refusals all read against the same thread"
)]
#[tokio::test]
async fn comment_listing_window_is_equivalent_across_transports() -> anyhow::Result<()> {
    let root = temp_vault("comment-window");
    run_cli(
        &root,
        &["doc", "create", "--type", "doc", "--title", "Windowed"],
        None,
    );
    for n in 1..=5_u32 {
        run_cli(
            &root,
            &[
                "doc",
                "comment",
                "add",
                "windowed",
                "--body",
                &format!("comment {n}"),
            ],
            None,
        );
    }
    run_cli(
        &root,
        &[
            "doc",
            "comment",
            "add",
            "windowed",
            "--body",
            "a reply",
            "--reply-to",
            "c1",
        ],
        None,
    );

    // The CLI listing is an index: `id author at` per entry, the window
    // line, and the version footer.
    let index_ids = |listing: &str| -> Vec<String> {
        listing
            .lines()
            .filter(|line| line.starts_with('c'))
            .map(|line| {
                line.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    };

    let full = run_cli(&root, &["doc", "comment", "list", "windowed"], None);
    assert_eq!(
        index_ids(&full),
        ["c1", "c1-r1", "c2", "c3", "c4", "c5"],
        "the full CLI index in thread order: {full}"
    );
    assert!(
        full.contains("showing 6 of 6 comment(s)"),
        "the CLI window line states the count: {full}"
    );

    let (server_handle, client) = spawn(Vault::discover(&root)?).await;

    // The same vault through the comments tool: the same entries.
    let mcp_full = call_ok(
        "mcp comments list",
        &client,
        "comments",
        json!({"target": "windowed", "op": "list", "limit": 20, "offset": 0}),
    )
    .await?;
    let mcp_full_ids = mcp_index_ids(&mcp_full);
    assert_eq!(
        mcp_full_ids,
        index_ids(&full),
        "both transports serve the same index"
    );
    assert_eq!(mcp_full["total"], json!(6));

    // The same window (limit 2, offset 1) serves the same page.
    let cli_window = run_cli(
        &root,
        &[
            "doc", "comment", "list", "windowed", "--limit", "2", "--offset", "1",
        ],
        None,
    );
    let mcp_window = call_ok(
        "mcp comments window",
        &client,
        "comments",
        json!({"target": "windowed", "op": "list", "limit": 2, "offset": 1}),
    )
    .await?;
    assert_eq!(
        mcp_index_ids(&mcp_window),
        index_ids(&cli_window),
        "the window serves the same page on both transports"
    );
    assert_eq!(
        index_ids(&cli_window),
        ["c1-r1", "c2"],
        "the page skips one entry then caps at two: {cli_window}"
    );
    assert!(
        cli_window.contains("showing 2 of 6 comment(s) (limit: 2, offset: 1)"),
        "the CLI window line carries the cap and the skip: {cli_window}"
    );
    assert_eq!(mcp_window["limit"], json!(2));
    assert_eq!(mcp_window["offset"], json!(1));
    assert_eq!(mcp_window["total"], json!(6));

    // A past-end window is an empty page on both — not an error.
    let cli_past = run_cli(
        &root,
        &["doc", "comment", "list", "windowed", "--offset", "9"],
        None,
    );
    assert!(
        cli_past.contains("no comments in this window (thread: 6)"),
        "the CLI empty window names the thread: {cli_past}"
    );
    let mcp_past = call_ok(
        "mcp comments past end",
        &client,
        "comments",
        json!({"target": "windowed", "op": "list", "limit": 20, "offset": 9}),
    )
    .await?;
    assert_eq!(mcp_past["comments"], json!([]), "{mcp_past}");
    assert_eq!(mcp_past["total"], json!(6), "{mcp_past}");

    // `limit 0` rejects loudly on both transports.
    let (code, stderr) = run_cli_raw(
        &root,
        &["doc", "comment", "list", "windowed", "--limit", "0"],
    );
    assert_eq!(code, Some(2), "the CLI limit-0 refusal: {stderr}");
    assert!(
        stderr.contains("limit must be >= 1"),
        "the CLI refusal names the contract: {stderr}"
    );
    let refused = bounded_call(
        "mcp comments limit 0",
        &client,
        CallToolRequestParams::new("comments").with_arguments(args(&json!({
            "target": "windowed",
            "op": "list",
            "limit": 0
        }))),
    )
    .await?;
    assert!(
        refused.is_error.unwrap_or(false),
        "the MCP limit-0 refusal is an error result"
    );
    assert!(
        first_text(&refused).contains("limit must be >= 1"),
        "the MCP refusal names the same contract: {}",
        first_text(&refused)
    );
    teardown(server_handle, client).await;

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

/// Extracted index ids from a `comments` listing result.
fn mcp_index_ids(result: &Value) -> Vec<String> {
    result["comments"]
        .as_array()
        .expect("comments array")
        .iter()
        .map(|entry| entry["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Anchor-only opt-out, NO token: applies on both transports; a
/// subsequent miss carries the same named recovery and writes zero bytes
/// on both.
#[tokio::test]
async fn policy_anchor_only_opt_out_applies_and_misses_equivalently() {
    let pair = policy_pair("policy-anchor");

    run_cli(
        &pair.cli_vault,
        &[
            "edit",
            "policy-doc",
            "--kind",
            "search_replace",
            "--anchor",
            "policy anchor line",
            "--content",
            "policy anchor replaced",
            "--anchor-only",
        ],
        None,
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    call_ok(
        "anchor-only apply",
        &client,
        "edit",
        json!({
            "target": "policy-doc",
            "operations": [{
                "op": "search_replace",
                "anchor": "policy anchor line",
                "content": "policy anchor replaced",
                "anchor_only": true,
            }],
        }),
    )
    .await
    .expect("the opt-out applies on MCP");
    assert_trees_equivalent(&pair, "policy_anchor_only_apply");

    // MISS on the CLI: named recovery, zero bytes, the applied edit survives.
    let (code, stderr) = run_cli_raw(
        &pair.cli_vault,
        &[
            "edit",
            "policy-doc",
            "--kind",
            "search_replace",
            "--anchor",
            "zzz no such line",
            "--content",
            "nothing",
            "--anchor-only",
        ],
    );
    assert_eq!(code, Some(2), "the miss rejects: {stderr}");
    assert!(
        stderr.contains("matches no line") && stderr.contains("re-read the doc"),
        "the CLI miss carries the named recovery: {stderr}"
    );
    let cli_after = fs::read(policy_doc_path(&pair.cli_vault)).expect("fixture");
    assert!(
        String::from_utf8_lossy(&cli_after).contains("policy anchor replaced"),
        "the successful apply survived the miss"
    );

    // MISS on MCP: the same recovery wording, zero bytes.
    let mcp_before = fs::read(policy_doc_path(&pair.mcp_vault)).expect("fixture");
    let (mcp_envelope, mcp_after) = {
        let result = bounded_call(
            "anchor-only miss",
            &client,
            CallToolRequestParams::new("edit").with_arguments(args(&json!({
                "target": "policy-doc",
                "operations": [{
                    "op": "search_replace",
                    "anchor": "zzz no such line",
                    "content": "nothing",
                    "anchor_only": true,
                }],
            }))),
        )
        .await
        .expect("the miss reaches the server");
        assert!(result.is_error.unwrap_or(false), "the miss rejects");
        let envelope: Value =
            serde_json::from_str(&first_text(&result)).expect("the ONE envelope parses");
        let after = fs::read(policy_doc_path(&pair.mcp_vault)).expect("fixture");
        (envelope, after)
    };
    let mcp_text = mcp_envelope.to_string();
    assert!(
        mcp_text.contains("matches no line") && mcp_text.contains("re-read the doc"),
        "the MCP miss carries the same named recovery: {mcp_envelope}"
    );
    assert_eq!(mcp_before, mcp_after, "zero bytes on the MCP miss");
    teardown(server_handle, client).await;
}

/// Read-only surfaces carry no class and no token field: the same read
/// output shape on both transports (the read-only partition check's
/// behavioural half).
#[tokio::test]
async fn policy_read_only_surfaces_are_tokenless_on_both_transports() {
    let pair = policy_pair("policy-readonly");
    let cli_stdout = run_cli(&pair.cli_vault, &["read", "--json", "policy-doc"], None);
    let cli_read: Value = serde_json::from_str(&cli_stdout).expect("CLI read --json");

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let mcp_read = call_ok(
        "read-only read",
        &client,
        "read",
        json!({"target": "policy-doc"}),
    )
    .await
    .expect("MCP read");
    teardown(server_handle, client).await;

    // The fixture is written by the same CLI into both vaults, but the
    // auto `created`/`updated` stamps are wall-clock: the content TOKEN
    // differs across the two vaults by construction. The read-only
    // contract is therefore the SHAPE, not token equality: both serve a
    // version token and the same target kind, and neither carries a
    // guard field.
    assert!(
        cli_read["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:")),
        "the CLI read serves a content token: {cli_read}"
    );
    assert!(
        mcp_read["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:")),
        "the MCP read serves a content token: {mcp_read}"
    );
    assert_eq!(cli_read["target"], mcp_read["target"]);
}

// ---------------------------------------------------------------------------
// Demotion parity: an artifact finding never fails the
// mutation on either transport — it rides the MCP payload as a bounded
// structured warning and the CLI's stderr as the frozen `warning:` line.
// ---------------------------------------------------------------------------

/// Run the CLI expecting success; returns `(stdout, stderr)`.
fn run_cli_capture(vault: &Path, args: &[&str], stdin: Option<&str>) -> (String, String) {
    let mut command = Command::new(nask_bin());
    command.current_dir(vault).args(args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask binary");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("stdin piped")
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    let output = child.wait_with_output().expect("nask binary runs");
    assert!(
        output.status.success(),
        "nask {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    (
        String::from_utf8(output.stdout).expect("stdout utf8"),
        String::from_utf8(output.stderr).expect("stderr utf8"),
    )
}

#[tokio::test]
async fn doc_create_demotes_the_same_conformance_findings_on_both_transports() {
    let pair = Pair::new("doc-create-demoted");
    // The body omits the `doc` type's required sections, so the create
    // carries artifact findings by construction — which must not fail it.
    let body = "# Demoted\n\n## Context\n\nctx\n";

    let (stdout, stderr) = run_cli_capture(
        &pair.cli_vault,
        &[
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Demoted",
            "--body-file",
            "-",
        ],
        Some(body),
    );
    assert!(stdout.contains("demoted.md"), "the create lands: {stdout}");
    assert!(
        stderr.contains("warning: docs/knowledge/demoted.md:") && stderr.contains("SECTIONS"),
        "the CLI renders the demoted finding on stderr: {stderr}"
    );
    assert!(
        stderr.contains("(fix: doctor_fix)"),
        "the fix token rides the line: {stderr}"
    );

    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let payload = call_ok(
        "doc_create",
        &client,
        "doc_create",
        json!({"doc_type": "doc", "title": "Demoted", "body": body}),
    )
    .await
    .expect("mcp doc_create");
    teardown(server_handle, client).await;

    let warnings = payload["warnings"].as_array().expect("warnings array");
    let sections = warnings
        .iter()
        .find(|warning| warning["rule"] == "SECTIONS")
        .expect("a SECTIONS warning rides the payload");
    assert_eq!(sections["severity"], "error");
    assert_eq!(sections["path"], "docs/knowledge/demoted.md");
    assert_eq!(sections["fix"], "doctor_fix");
    assert_eq!(payload["warnings_count"], warnings.len());
    assert!(
        payload.get("warnings_truncated").is_none(),
        "the false truncation flag stays omitted: {payload}"
    );

    assert_trees_equivalent(&pair, "doc_create demoted");
}

#[tokio::test]
async fn issue_update_allow_replace_names_the_replaced_sections_on_both_transports() {
    let pair = Pair::new("issue-body-replace");
    let original = "# Replace Me\n\nnimble\n\n## Context\n\nctx\n\n## Subtasks\n\n- [ ] one\n";
    let replaced = "# Replace Me\n\nnimble\n\n## Context\n\nctx\n";

    // CLI: create the issue, then the opted-in whole-container write.
    run_cli(
        &pair.cli_vault,
        &[
            "issue",
            "create",
            "--title",
            "Replace Me",
            "--body-file",
            "-",
        ],
        Some(original),
    );
    let cli_id = cli_issue_id(&pair.cli_vault);
    let shown: Value = serde_json::from_str(&run_cli(
        &pair.cli_vault,
        &["issue", "show", &cli_id, "--json"],
        None,
    ))
    .expect("issue show --json");
    let version = shown["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let (_stdout, stderr) = run_cli_capture(
        &pair.cli_vault,
        &[
            "issue",
            "update",
            &cli_id,
            "--expect-version",
            &version,
            "--body-file",
            "-",
            "--allow-replace",
        ],
        Some(replaced),
    );
    assert!(
        stderr.contains("warning:") && stderr.contains("Subtasks"),
        "the CLI names what the opted-in write replaced: {stderr}"
    );

    // MCP: the same write through the tool, then the structured warning.
    let (server_handle, client) = spawn(Vault::discover(&pair.mcp_vault).expect("discover")).await;
    let created = call_ok(
        "issue_create",
        &client,
        "issue_create",
        json!({"title": "Replace Me", "body": original}),
    )
    .await
    .expect("mcp issue_create");
    let mcp_id = created["id"].as_str().expect("issue id").to_string();
    let mcp_version = created["version"]
        .as_str()
        .expect("version token")
        .to_string();
    let updated = call_ok(
        "issue_update",
        &client,
        "issue_update",
        json!({
            "id": mcp_id,
            "expect_version": mcp_version,
            "body": replaced,
            "allow_replace": true
        }),
    )
    .await
    .expect("mcp issue_update");
    teardown(server_handle, client).await;

    let warnings = updated["warnings"].as_array().expect("warnings array");
    let body_warning = &warnings[0];
    assert_eq!(body_warning["rule"], "BODY");
    assert_eq!(body_warning["severity"], "warning");
    assert_eq!(body_warning["fix"], "edit");
    assert!(
        body_warning["message"]
            .as_str()
            .is_some_and(|message| message.contains("Subtasks")),
        "the warning names what was replaced: {body_warning}"
    );
    assert!(
        !body_warning["message"]
            .as_str()
            .is_some_and(|message| message.contains("Context")),
        "only the removed section is named: {body_warning}"
    );

    assert_trees_equivalent(&pair, "issue_update allow_replace");
}

async fn teardown(server_handle: tokio::task::JoinHandle<anyhow::Result<()>>, client: Client) {
    client.cancel().await.expect("client cancels");
    server_handle
        .await
        .expect("server task joins")
        .expect("server exits cleanly");
}
