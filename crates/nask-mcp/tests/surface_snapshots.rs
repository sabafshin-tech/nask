// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Surface snapshots: golden JSON-schema records of the MCP tool
//! surface.
//!
//! Contract: the committed files under `tests/snapshots/` are the golden
//! record of the current MCP tool surface. Any change to a tool's
//! input/output JSON schema, description, or annotations fails this test
//! until the goldens are deliberately refreshed.
//!
//! Capture source: the REAL registry — `NaskServer::tool_router()`,
//! the same rmcp/schemars generation path the parity registry-walk test
//! (`mcp_test.rs`) uses. Nothing here is hand-maintained.
//!
//! File layout (one file per tool, plus the `tools/list` ordering):
//!
//! ```text
//! crates/nask-mcp/tests/snapshots/
//! ├── tools_list_order.json     # names array in registry (sorted) order
//! └── tools/<tool_name>.json    # full serialized Tool record
//! ```
//!
//! Gating (both directions):
//!
//! - live tool without a golden → FAIL (added tool)
//! - golden without a live tool → FAIL (renamed OR removed tool)
//! - content drift on any field → FAIL
//! - `tools_list_order.json` mismatch → FAIL (ordering/membership drift)
//!
//! Determinism: schema generation runs through schemars at runtime, so
//! key order is normalized by recursive sorting before serialization
//! (this tree's `serde_json` builds maps in insertion order); output is
//! pretty-printed with a trailing newline. Byte-stable across runs on
//! the same tree.
//!
//! Regeneration (deliberate, in the PR that changes the surface):
//!
//! ```sh
//! UPDATE_SNAPSHOTS=1 cargo test -p nask-mcp --test surface_snapshots
//! ```
//!
//! Update mode rewrites every golden (purging stale files first) and
//! then re-runs the same comparison, so a regenerated tree must still
//! pass the gate. Review the diff of `tests/snapshots/` like code.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use nask_mcp::NaskServer;
use rmcp::model::Tool;

/// Golden directory, relative to the crate manifest.
const SNAPSHOTS_DIR: &str = "tests/snapshots";
/// Per-tool golden subdirectory.
const TOOLS_SUBDIR: &str = "tools";
/// `tools/list` ordering snapshot file name.
const ORDER_FILE: &str = "tools_list_order.json";

/// Recursively rebuild the value with object keys in sorted order.
///
/// This tree's `serde_json` preserves insertion order (`preserve_order`),
/// and schemars/rmcp emit keys in generation order — deterministic for a
/// given tree, but not sorted. Sorting normalizes the serialization so
/// the goldens are stable under unrelated refactors that only reorder
/// struct fields or map inserts.
///
/// # Panics
///
/// Panics only if `serde_json` cannot round-trip its own values — not
/// reachable for values built by `serde_json` itself.
#[must_use]
pub fn sort_keys(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> =
                map.iter().map(|(k, v)| (k.clone(), sort_keys(v))).collect();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(sort_keys).collect())
        }
        other => other.clone(),
    }
}

/// Canonical golden text for a JSON value: key-sorted, pretty-printed,
/// trailing newline (git-diff friendly, byte-stable).
///
/// # Panics
///
/// Panics only if `serde_json` cannot serialize its own values — not
/// reachable for values built by `serde_json` itself.
#[must_use]
pub fn canonical_pretty(value: &serde_json::Value) -> String {
    let mut text = serde_json::to_string_pretty(&sort_keys(value)).expect("value serializes");
    text.push('\n');
    text
}

/// First differing lines between the golden text and the live text, as a
/// bounded `-`/`+` hint block. A diagnostic aid only — the committed diff
/// (`git diff tests/snapshots`) remains the authoritative review artifact.
#[must_use]
pub fn summarize_diff(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let span = expected_lines.len().max(actual_lines.len());
    let hints: Vec<String> = (0..span)
        .filter_map(|i| {
            let e = expected_lines.get(i).copied();
            let a = actual_lines.get(i).copied();
            (e != a).then(|| {
                format!(
                    "  line {}: - {} / + {}",
                    i + 1,
                    e.unwrap_or("<absent>"),
                    a.unwrap_or("<absent>")
                )
            })
        })
        .take(8)
        .collect();
    let truncated = usize::from(hints.len() == 8);
    format!(
        "{} golden vs {} live lines; first differences:\n{}\n{}",
        expected_lines.len(),
        actual_lines.len(),
        hints.join("\n"),
        ("  … more differences omitted\n").repeat(truncated),
    )
}

/// Deliberate regeneration: rewrite every golden from the live
/// registry (purging stale files first), then let the caller fall
/// through to the same gate so a regenerated tree must pass it.
fn regenerate_goldens(tools_dir: &Path, order_path: &Path, tools: &[Tool]) {
    fs::create_dir_all(tools_dir).expect("create snapshots/tools dir");
    let purged: Vec<PathBuf> = fs::read_dir(tools_dir)
        .expect("read snapshots/tools dir")
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .map(|entry| entry.path())
        .collect();
    for path in purged {
        fs::remove_file(path).expect("remove stale golden");
    }
    for tool in tools {
        let value = serde_json::to_value(tool).expect("tool serializes");
        fs::write(
            tools_dir.join(format!("{}.json", tool.name)),
            canonical_pretty(&value),
        )
        .expect("write tool golden");
    }
    let names: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    fs::write(
        order_path,
        canonical_pretty(&serde_json::to_value(&names).expect("names")),
    )
    .expect("write ordering snapshot");
    println!(
        "UPDATE_SNAPSHOTS=1: wrote {} tool goldens + ordering snapshot",
        tools.len()
    );
}

/// Every tool's full serialized [`rmcp::model::Tool`] record: name,
/// title, description, `inputSchema`, `outputSchema` (when present),
/// annotations. Full-record capture gates annotation/description drift
/// too — they are part of the agent-facing surface.
#[test]
fn mcp_tool_surface_matches_golden_snapshots() {
    let snapshots_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOTS_DIR);
    let tools_dir = snapshots_dir.join(TOOLS_SUBDIR);
    let order_path = snapshots_dir.join(ORDER_FILE);

    // REAL registry walk — the same source the parity test uses.
    let tools = NaskServer::tool_router().list_all();
    assert!(
        !tools.is_empty(),
        "registry walk returned no tools — capture source is broken"
    );
    let live_names: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();

    // Deliberate regeneration path: rewrite goldens (stale purge first),
    // then fall through to the same gate so a regenerated tree must pass.
    if std::env::var("UPDATE_SNAPSHOTS").is_ok_and(|v| v == "1") {
        regenerate_goldens(&tools_dir, &order_path, &tools);
    }

    let mut failures: Vec<String> = Vec::new();

    // Live tool → golden: missing or drifted.
    for tool in &tools {
        let golden_path = tools_dir.join(format!("{}.json", tool.name));
        let Ok(expected) = fs::read_to_string(&golden_path) else {
            failures.push(format!(
                "missing golden for `{}` ({}) — added tool? regenerate with \
                 UPDATE_SNAPSHOTS=1 cargo test -p nask-mcp --test surface_snapshots",
                tool.name,
                golden_path.display(),
            ));
            continue;
        };
        let value = serde_json::to_value(tool).expect("tool serializes");
        let actual = canonical_pretty(&value);
        if expected != actual {
            failures.push(format!(
                "schema drift on `{}` — refresh the golden deliberately:\n{}",
                tool.name,
                summarize_diff(&expected, &actual),
            ));
        }
    }

    // Golden → live tool: renamed or removed (the other direction).
    if let Ok(entries) = fs::read_dir(&tools_dir) {
        let stale: Vec<String> = entries
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .filter_map(|entry| {
                entry
                    .path()
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .filter(|stem| !live_names.contains(stem.as_str()))
            .collect();
        if !stale.is_empty() {
            failures.push(format!(
                "stale goldens with no live tool — rename or removal not reflected:\n  {}",
                stale.join("\n  "),
            ));
        }
    }

    // Ordering/membership snapshot: pins the exact tools/list name set
    // and order (rmcp sorts by name), strengthening rename detection.
    match fs::read_to_string(&order_path) {
        Err(_) => failures.push(format!(
            "missing ordering snapshot ({}) — regenerate with UPDATE_SNAPSHOTS=1",
            order_path.display(),
        )),
        Ok(expected) => {
            let actual = canonical_pretty(&serde_json::to_value(&live_names).expect("names"));
            if expected != actual {
                failures.push(format!(
                    "tools/list ordering or membership drifted:\n{}",
                    summarize_diff(&expected, &actual),
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "\nMCP tool surface drifted from golden snapshots ({} failure(s)):\n\n{}\n\n\
         If the change is deliberate, regenerate in the SAME PR: \
         UPDATE_SNAPSHOTS=1 cargo test -p nask-mcp --test surface_snapshots \
         and review the tests/snapshots/ diff.",
        failures.len(),
        failures.join("\n\n"),
    );
}

/// Consumer-visible tool text never advertises retired MCP
/// tool names. The vault-guide / op-reference guards cover the resources;
/// this walks the LIVE tool registry (descriptions + schemas) with the
/// same one-table rule, so no record can silently drift.
#[test]
fn tool_records_never_advertise_retired_tool_names() {
    let tools = NaskServer::tool_router().list_all();
    let routes = nask_core::tool_filter::RETIRED_TOOL_ROUTES;
    assert!(
        routes.len() >= 57,
        "the retired-route table lost its entries: {routes:?}"
    );
    for tool in &tools {
        let record = serde_json::to_string(&serde_json::to_value(tool).expect("tool serializes"))
            .expect("record serializes");
        for (retired, _) in routes {
            assert!(
                !record.contains(retired),
                "tool `{}` advertises retired MCP tool {retired:?} — present it as its \
                 fold successor instead",
                tool.name,
            );
        }
    }
}

/// Drift gate: the shared gating table
/// ([`nask_api::TOOL_ANNOTATIONS`]) must stay equal to the live registry's
/// `(name, destructive_hint)` pairs joined with the `CLI_ONLY` destructive
/// synthetic names. The CLI gates commands from this table (it cannot walk
/// the rmcp router), so a handler annotation change or an added tool
/// without a table row would silently diverge CLI gating from server
/// gating.
#[test]
fn gating_table_matches_registry_annotations() {
    use std::collections::BTreeMap;

    let router_pairs: BTreeMap<String, bool> = NaskServer::tool_router()
        .list_all()
        .into_iter()
        .map(|tool| {
            let destructive = tool
                .annotations
                .as_ref()
                .and_then(|a| a.destructive_hint)
                .unwrap_or(false);
            (tool.name.to_string(), destructive)
        })
        .collect();

    let mut table: BTreeMap<&str, bool> = BTreeMap::new();
    for (name, destructive) in nask_api::TOOL_ANNOTATIONS {
        let prev = table.insert(name, *destructive);
        assert!(prev.is_none(), "duplicate gating-table name: {name}");
    }

    // 1. Coverage + flag equality: every live tool appears in the table
    //    with the SAME destructive hint its handler declares.
    let mut drift: Vec<String> = Vec::new();
    for (name, destructive) in &router_pairs {
        match table.get(name.as_str()) {
            None => drift.push(format!(
                "`{name}` missing from nask_api::TOOL_ANNOTATIONS — add it (destructive: \
                 {destructive})"
            )),
            Some(table_flag) if table_flag != destructive => drift.push(format!(
                "`{name}` destructive flag drifted: registry says {destructive}, table says \
                 {table_flag}"
            )),
            Some(_) => {}
        }
    }

    // 2. Table extras beyond the registry are exactly the known CLI_ONLY
    //    destructive synthetic names (commands gated without an MCP
    //    counterpart). Anything else in the table but not in the router is
    //    a typo or a removed tool.
    let known_cli_only: &[&str] = &[
        "doc_delete",
        "doc_edit",
        "issue_delete",
        "issue_edit",
        "doctor",
    ];
    let extras: Vec<&str> = table
        .keys()
        .copied()
        .filter(|name| !router_pairs.contains_key(*name))
        .collect();
    let unexpected: Vec<&str> = extras
        .iter()
        .copied()
        .filter(|name| !known_cli_only.contains(name))
        .collect();
    assert!(
        unexpected.is_empty(),
        "gating-table entries with no live tool and not in the known CLI_ONLY set: \
         {unexpected:?}"
    );
    let missing_cli_only: Vec<&str> = known_cli_only
        .iter()
        .copied()
        .filter(|name| !extras.contains(name))
        .collect();
    assert!(
        missing_cli_only.is_empty(),
        "CLI_ONLY synthetic names dropped from the gating table: {missing_cli_only:?}"
    );

    assert!(
        drift.is_empty(),
        "\nnask_api::TOOL_ANNOTATIONS drifted from the live tool registry:\n  {}\n\n\
         Update crates/nask-api/src/gating.rs in the SAME PR as the surface change.",
        drift.join("\n  "),
    );
}

/// Every live tool record is served without an `outputSchema` (the
/// tool-list economy policy). rmcp derives one from each tool's `Json<T>`
/// return type at macro expansion, so this gate locks the
/// composition-root suppression: a re-added schema — or a tool registered
/// outside the root — fails here.
///
/// Reach: the composed registry — this walks the router the server is
/// built from, so it locks the suppression at its single construction
/// point. The wire half of the policy — the served `tools/list` carries
/// no schema AND a `Json<T>` result still populates
/// `structuredContent` — is locked by this gate's pair,
/// `tool_list_omits_output_schema_and_calls_keep_structured_content` in
/// `tests/mcp_test.rs`.
#[test]
fn every_live_tool_record_omits_the_output_schema() {
    let tools = NaskServer::tool_router().list_all();
    assert!(
        !tools.is_empty(),
        "registry walk returned no tools — capture source is broken"
    );
    let with_schema: Vec<&str> = tools
        .iter()
        .filter(|tool| tool.output_schema.is_some())
        .map(|tool| tool.name.as_ref())
        .collect();
    assert!(
        with_schema.is_empty(),
        "tools still declare an outputSchema — the suppression regressed: {with_schema:?}",
    );
}

/// Every live tool record declares the per-call `full_payload` escape
/// hatch: the content gate's uniform,
/// connection-independent argument — `tools/list` never varies per
/// connection. The property is injected on the composed records, so the
/// goldens capture it and a tool registered outside the composition root
/// fails here.
#[test]
fn every_live_tool_declares_the_full_payload_escape_hatch() {
    let tools = NaskServer::tool_router().list_all();
    assert!(
        !tools.is_empty(),
        "registry walk returned no tools — capture source is broken"
    );
    for tool in &tools {
        let property = tool
            .input_schema
            .get("properties")
            .and_then(|properties| properties.get("full_payload"))
            .unwrap_or_else(|| panic!("tool {} does not declare full_payload", tool.name));
        assert_eq!(
            property.get("type").and_then(|value| value.as_str()),
            Some("boolean"),
            "tool {}: the escape hatch is a boolean",
            tool.name
        );
    }
}
