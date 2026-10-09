// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Tool-gating metadata shared by both frontends.
//!
//! `tools:` gating in `nask.yaml` needs the same two facts on each side of
//! the CLI/MCP split: the gated surface-element name and whether it is
//! destructive (the flag [`nask_core::tool_filter::ToolFilter`] reasons
//! about). Keeping the table in the shared layer avoids walking the rmcp
//! tool router (`NaskServer::tool_router()`) from the CLI, which would
//! link the whole server stack into the CLI binary for a list of
//! name/bool pairs.
//!
//! The table below is that data, hoisted into the shared layer. It is
//! generated from the golden surface snapshots (annotations are part of
//! the captured per-tool records) plus the five `CLI_ONLY` destructive
//! synthetic names, and it is kept honest by a drift gate:
//! `surface_snapshots.rs` asserts the table equals the live router's
//! annotations joined with the CLI-only set, so an annotation change or a
//! new tool fails the gate until the table is updated.
//!
//! Order is alphabetical by name (router tools first, then the CLI-only
//! synthetics) — keep it stable so diffs stay readable.

/// `(name, destructive)` for every gated surface element: all 23 router
/// tools followed by the 5 `CLI_ONLY` synthetic names
/// (`doc_delete`, `doc_edit`, `issue_delete`, `issue_edit`, `doctor`).
pub const TOOL_ANNOTATIONS: &[(&str, bool)] = &[
    // The archive hydrate verb — non-destructive (it
    // writes a markdown projection; the archive record is kept).
    ("archive_hydrate", false),
    // The unified comments surface: it both reads and writes, and the
    // update op replaces an existing comment body — destructive.
    ("comments", true),
    ("config", false),
    ("config_set", false),
    ("delete", true),
    ("doc_create", true),
    ("doc_import", true),
    ("doc_rename", true),
    // The doctor repair catalogue's MCP face
    // (destructive: it writes content, config, and derived state).
    ("doctor_fix", true),
    ("edit", true),
    // Destructive: removes compacted markdown files; content preserved archive-side.
    ("issue_archive", true),
    ("issue_create", false),
    ("issue_update", false),
    ("list", false),
    ("list_elements", false),
    ("read", false),
    // Non-destructive: derived state only.
    ("reindex", false),
    ("resource_get", false),
    ("restore", false),
    ("search", false),
    ("validate", false),
    // The fix-based formatter: destructive — it rewrites fixed files in
    // place (each file behind the core safety gates).
    ("vault_fmt", true),
    ("vault_info", false),
    // CLI_ONLY synthetic gated names — commands without an MCP
    // counterpart that config may still reference in deny/enable lists.
    ("doc_delete", true),
    ("doc_edit", true),
    ("issue_delete", true),
    ("issue_edit", true),
    // The bare `vault doctor` diagnose path is
    // read-only (the repair verb `vault doctor fix` maps to the real
    // `doctor_fix` tool above), so the synthetic name is non-destructive.
    ("doctor", false),
];

/// The always-enabled floor: tools that are never disabled by
/// `tools:` config, so the read/validate recovery surface survives a
/// `preset: safe` or a blanket deny. BOTH frontends short-circuit on this
/// set before consulting [`nask_core::tool_filter::ToolFilter::is_enabled`]
/// — MCP in `list_tools`/`call_tool`, the CLI in help hiding and the
/// parse-time enforcement predicate — so visibility and enforcement can
/// never disagree across transports. `config` is on the floor so a gating
/// edit can always be inspected and repaired from the tool surface.
/// `doctor` keeps its separate root-token exemption (the repair path).
pub const ALWAYS_ENABLED: &[&str] = &["config", "validate", "vault_info"];

/// Whether `tool` is on the always-enabled floor.
#[must_use]
pub fn is_always_enabled(tool: &str) -> bool {
    ALWAYS_ENABLED.contains(&tool)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)] // tests unwrap freely

    #[test]
    fn tool_annotations_names_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for (name, _) in super::TOOL_ANNOTATIONS {
            assert!(seen.insert(*name), "duplicate gating name: {name}");
        }
        assert_eq!(
            seen.len(),
            super::TOOL_ANNOTATIONS.len(),
            "table carries duplicate names"
        );
    }
}
