// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! User-facing vocabulary gate: live MCP descriptors.
//!
//! The MCP side of the boundary is every string a client can observe
//! without reading the source: the tool records (`tools/list` — name,
//! title, description, `inputSchema` including every schemars-generated
//! `description`; the served records carry no `outputSchema` by policy,
//! so the tool half is the one schema), the resource records
//! (`resources/list` — uri, name, description), and the prompt records
//! (`prompts/list` — name, description). The frozen
//! `tests/snapshots/tools/*.json` goldens are byte-compared with the live
//! registry by `surface_snapshots.rs`; this test walks the LIVE registry
//! so a leak is caught the moment a description or doc comment changes —
//! before any golden refresh.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_api::vocabulary::{VocabularyFinding, scan_text};

/// One finding rendered for the assertion message.
fn render(findings: &[VocabularyFinding]) -> String {
    findings
        .iter()
        .map(VocabularyFinding::render)
        .collect::<Vec<_>>()
        .join("\n")
}

/// A deterministic vault for the resource listing (the templates arm
/// needs a real vault; the static resources do not).
fn fixture_vault() -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-vocabulary-gate-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    nask_core::vault::Vault::init(&dir, "TEST").expect("fixture vault");
    dir
}

/// Every live tool record carries zero banned vocabulary. The walk
/// serializes each tool exactly as `tools/list` serves it, so schema
/// descriptions (which come from `///` docs on schemars types) are
/// covered by construction.
#[test]
fn live_mcp_tool_descriptors_carry_no_process_vocabulary() {
    let tools = nask_mcp::NaskServer::tool_router().list_all();
    assert!(
        tools.len() >= 21,
        "expected the live tool registry, found {}",
        tools.len()
    );
    let mut findings = Vec::new();
    for tool in &tools {
        let record =
            serde_json::to_string_pretty(&serde_json::to_value(tool).expect("tool serializes"))
                .expect("record serializes");
        let surface = format!("mcp/tool/{}", tool.name);
        findings.extend(scan_text(&surface, &record));
    }
    assert!(
        findings.is_empty(),
        "live MCP tool records carry user-facing process vocabulary:\n{}",
        render(&findings)
    );
}

/// Every live prompt record carries zero banned vocabulary.
#[test]
fn live_mcp_prompt_descriptors_carry_no_process_vocabulary() {
    let prompts = nask_mcp::NaskServer::prompt_router().list_all();
    assert!(
        !prompts.is_empty(),
        "expected the prompt registry to be non-empty"
    );
    let mut findings = Vec::new();
    for prompt in &prompts {
        let record =
            serde_json::to_string_pretty(&serde_json::to_value(prompt).expect("prompt serializes"))
                .expect("record serializes");
        let surface = format!("mcp/prompt/{}", prompt.name);
        findings.extend(scan_text(&surface, &record));
    }
    assert!(
        findings.is_empty(),
        "live MCP prompt records carry user-facing process vocabulary:\n{}",
        render(&findings)
    );
}

/// The resource listing (the served `resources/list` records) carries
/// zero banned vocabulary — the descriptors and every static resource
/// name/title.
#[test]
fn live_mcp_resource_descriptors_carry_no_process_vocabulary() {
    let vault = nask_core::vault::Vault::init(&fixture_vault(), "TEST").expect("fixture vault");
    let listing = nask_mcp::resource_listing(&vault).expect("listing assembly");
    assert!(
        listing.len() >= 5,
        "expected the static resource set, found {}",
        listing.len()
    );
    let mut findings = Vec::new();
    for resource in &listing {
        let record = format!(
            "{}\n{}\n{}",
            resource.uri,
            resource.name,
            resource.description.clone().unwrap_or_default()
        );
        let surface = format!("mcp/resource/{}", resource.uri);
        findings.extend(scan_text(&surface, &record));
    }
    assert!(
        findings.is_empty(),
        "live MCP resource records carry user-facing process vocabulary:\n{}",
        render(&findings)
    );
}

/// Negative control: a descriptor carrying a decision-record reference
/// must fail the scan — a guard that cannot fail is not a guard.
#[test]
fn the_descriptor_scan_fails_on_the_pre_fix_schema_shape() {
    let pre_fix = "Optional on the ADR-0015 relaxed append/insert classes (absence \
                   proceeds through the internal in-call CAS-RMW; a supplied token is \
                   still enforced)";
    let findings = scan_text("mcp/tool/edit", pre_fix);
    assert!(
        findings.iter().any(|finding| finding.class == "adr-ref"),
        "the descriptor scan must catch the adr-ref class: {findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.class == "internal-contract"),
        "the descriptor scan must catch the internal-contract class: {findings:?}"
    );
}
