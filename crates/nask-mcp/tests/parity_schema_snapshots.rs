// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! CLI↔MCP per-op schema snapshots.
//!
//! Golden: `tests/snapshots/parity_schema_snapshot.json` — for every op
//! in the [`nask_api::PARITY`] table, the CLI argument surface (long
//! flags + positionals, via `nask_cli::command_arg_surface`) and the
//! MCP input schema (property names + required), captured from the REAL
//! registries (`Cli::command()` and `NaskServer::tool_router()`).
//! `MCP_ONLY` tools ride along with `"cli": null` — the golden makes
//! the fold mapping explicit.
//!
//! Gating: any drift on either side (new flag, removed arg, schema
//! property change) fails until the PR deliberately refreshes the
//! golden — the committed file is the CLI↔MCP per-op diff under review.
//! Regenerate in the SAME PR that changes a surface:
//!
//! ```sh
//! UPDATE_SNAPSHOTS=1 cargo test -p nask-mcp --test parity_schema_snapshots
//! ```
//!
//! The full MCP tool-record snapshots (descriptions, output schemas,
//! annotations) live in `surface_snapshots.rs`; this golden covers the
//! ARGUMENT surface per op pair. The name-only registry walk
//! (`mcp_test.rs` parity) is retained as the floor.
//!
//! Determinism mirrors `surface_snapshots.rs`: key order is normalized
//! by recursive sorting before serialization (this tree's `serde_json`
//! preserves insertion order), pretty-printed with a trailing newline.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

use nask_api::{CLI_ONLY, MCP_ONLY, PARITY};
use nask_mcp::NaskServer;
use rmcp::model::Tool;

const GOLDEN: &str = "tests/snapshots/parity_schema_snapshot.json";

/// Recursively rebuild the value with object keys in sorted order —
/// same normalization as `surface_snapshots.rs` (this tree's
/// `serde_json` preserves insertion order).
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

/// Canonical golden text: key-sorted, pretty-printed, trailing newline.
///
/// # Panics
///
/// Panics only if `serde_json` cannot round-trip its own values — not
/// reachable for values built by `serde_json` itself.
#[must_use]
pub fn canonical_pretty(value: &serde_json::Value) -> String {
    let mut text = serde_json::to_string_pretty(&sort_keys(value)).expect("value serializes");
    text.push('\n');
    text
}

/// The MCP input-schema argument surface of one tool: property names
/// (sorted) and the required list (sorted).
fn mcp_schema_of(tool: &Tool) -> serde_json::Value {
    let schema = &tool.input_schema;
    let properties: Vec<String> = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map(|props| props.keys().cloned().collect())
        .unwrap_or_default();
    let required: Vec<String> = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .map(|required| {
            required
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "properties": properties,
        "required": required,
    })
}

#[test]
fn parity_schema_snapshot_matches_live_surfaces() {
    let golden_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);

    // REAL registries — the same sources the name-walk parity uses.
    let cli_tree: BTreeSet<Vec<String>> = nask_cli::command_tree().into_iter().collect();
    let tools = NaskServer::tool_router().list_all();
    assert!(
        !tools.is_empty(),
        "registry walk returned no tools — capture source is broken"
    );

    let mut snapshot: BTreeMap<String, serde_json::Value> = BTreeMap::new();

    for (cli_path, tool_name) in PARITY {
        let cli = nask_cli::command_arg_surface(cli_path).unwrap_or_else(|| {
            panic!("PARITY path {cli_path:?} does not resolve in the clap tree")
        });
        let tool = tools
            .iter()
            .find(|tool| tool.name == *tool_name)
            .unwrap_or_else(|| panic!("PARITY tool {tool_name} missing from the MCP registry"));
        snapshot.insert(
            (*tool_name).to_string(),
            serde_json::json!({
                "cli": cli,
                "cli_path": cli_path,
                "mcp": mcp_schema_of(tool),
            }),
        );
    }

    // MCP_ONLY tools: no single CLI leaf (the golden documents the fold).
    for name in MCP_ONLY {
        let tool = tools
            .iter()
            .find(|tool| tool.name == *name)
            .unwrap_or_else(|| panic!("MCP_ONLY tool {name} missing from the registry"));
        snapshot.insert(
            (*name).to_string(),
            serde_json::json!({ "cli": serde_json::Value::Null, "mcp": mcp_schema_of(tool) }),
        );
    }

    let actual = canonical_pretty(&serde_json::to_value(&snapshot).expect("snapshot serializes"));

    if std::env::var("UPDATE_SNAPSHOTS").is_ok_and(|v| v == "1") {
        fs::write(&golden_path, &actual).expect("write parity schema snapshot golden");
        println!(
            "UPDATE_SNAPSHOTS=1: wrote {GOLDEN} ({} ops)",
            snapshot.len()
        );
    }

    let Ok(expected) = fs::read_to_string(&golden_path) else {
        panic!(
            "missing golden {GOLDEN} — regenerate deliberately with \
             UPDATE_SNAPSHOTS=1 cargo test -p nask-mcp --test parity_schema_snapshots"
        );
    };
    assert_eq!(
        expected, actual,
        "CLI↔MCP schema drift — refresh {GOLDEN} deliberately in the PR \
         that changes the surface (UPDATE_SNAPSHOTS=1 cargo test -p nask-mcp \
         --test parity_schema_snapshots)"
    );

    // Floor: every PARITY path must still resolve in the clap tree and
    // every mapped tool in the MCP registry (the name-walk's invariant,
    // restated here so this test stands alone).
    assert_eq!(
        PARITY.len() + CLI_ONLY.len(),
        cli_tree.len(),
        "the clap tree grew: extend PARITY or CLI_ONLY (the name-walk gate)"
    );
}
