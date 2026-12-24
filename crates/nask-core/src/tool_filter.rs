// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Tool gating: config-driven enable/disable of tool groups.
//!
//! Contract:
//! - Config shape: `nask.yaml` `tools:` block — deny-list + named presets
//!   (`safe`, `all-write`, `all`) + per-client overrides.
//! - Disable semantics: absent-from-list — a disabled tool is removed from
//!   MCP `tools/list`, CLI subcommand is hidden.
//! - Validation: unknown tool names in deny/enable lists → loud error at
//!   construction time.
//! - Hot-reload: the filter can be reloaded from config; `reload()` returns
//!   `true` when the effective enabled set changed.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A built-in preset that controls the baseline tool set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolPreset {
    /// All tools enabled (the default — no breaking change).
    All,
    /// Deny all tools with `destructive = true`; safe writes (the
    /// tracker: `issue_create`/`issue_update`) pass.
    /// Named `safe` deliberately — not `read-only`: safe tracker writes
    /// remain enabled, so a read-only name would misstate the contract.
    Safe,
    /// All tools enabled, including destructive ones.
    AllWrite,
}

/// Per-client tool configuration override.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientToolConfig {
    /// Baseline preset for this client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<ToolPreset>,
    /// Tool names to explicitly disable (overrides preset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    /// Tool names to explicitly enable (overrides deny + preset; use
    /// sparingly — the deny-list is the primary mechanism).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable: Option<Vec<String>>,
}

/// Top-level `tools:` block from `nask.yaml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolGatingConfig {
    /// Baseline preset for the default client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<ToolPreset>,
    /// Tool names to explicitly disable (overrides preset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    /// Tool names to explicitly enable (overrides deny + preset).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable: Option<Vec<String>>,
    /// Per-client overrides (keyed by client identifier).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clients: Option<HashMap<String, ClientToolConfig>>,
}

/// Metadata about a tool needed for gating decisions.
#[derive(Debug, Clone)]
pub struct ToolAnnotation {
    /// The tool name (must match names in PARITY + `MCP_ONLY`).
    pub name: String,
    /// Whether this tool has `destructive_hint = true`.
    pub destructive: bool,
}

/// Errors from constructing or reloading a [`ToolFilter`].
#[derive(Debug, Error)]
pub enum ToolFilterError {
    /// A tool name in the config deny/enable list is not a known tool.
    #[error("unknown tool name in tools config: {0}")]
    UnknownTool(String),
    /// The YAML config is malformed.
    #[error("invalid tools config: {0}")]
    InvalidConfig(String),
}

// ---------------------------------------------------------------------------
// ToolFilter
// ---------------------------------------------------------------------------

/// Decides whether a tool is enabled for a given client.
///
/// Constructed once from `nask.yaml` and the known tool set; reloaded
/// on config changes (hot-reload). The default state (no `tools:` block)
/// enables all tools.
#[derive(Debug, Clone)]
pub struct ToolFilter {
    /// Resolved default config (no per-client override).
    default_preset: ToolPreset,
    default_deny: HashSet<String>,
    default_enable: HashSet<String>,
    /// Per-client overrides.
    clients: HashMap<String, ResolvedClientConfig>,
    /// All known tool names → destructive flag.
    tool_map: HashMap<String, bool>,
}

#[derive(Debug, Clone)]
struct ResolvedClientConfig {
    preset: ToolPreset,
    deny: HashSet<String>,
    enable: HashSet<String>,
}

impl ToolFilter {
    // ------------------------------------------------------------------
    // Construction
    // ------------------------------------------------------------------

    /// Build a filter from a parsed config and the set of known tools.
    ///
    /// Validates that every tool name in deny/enable lists is a known tool
    /// (unknown names → [`ToolFilterError::UnknownTool`]).
    ///
    /// When `config` is the default (all fields `None`), the filter enables
    /// all tools — no breaking change.
    ///
    /// # Errors
    ///
    /// [`ToolFilterError::UnknownTool`] when any deny/enable name is not
    /// in `annotations`.
    pub fn new(
        config: ToolGatingConfig,
        annotations: &[ToolAnnotation],
    ) -> Result<Self, ToolFilterError> {
        let tool_map: HashMap<String, bool> = annotations
            .iter()
            .map(|a| (a.name.clone(), a.destructive))
            .collect();

        let all_tool_names: HashSet<&str> =
            tool_map.keys().map(std::string::String::as_str).collect();

        let default_preset = config.preset.unwrap_or(ToolPreset::All);

        // Validate deny list
        let default_deny = Self::validate_names(config.deny.unwrap_or_default(), &all_tool_names)?;

        // Validate enable list
        let default_enable =
            Self::validate_names(config.enable.unwrap_or_default(), &all_tool_names)?;

        // Validate per-client configs
        let mut clients = HashMap::new();
        if let Some(client_map) = config.clients {
            for (client_id, client_cfg) in client_map {
                let client_preset = client_cfg.preset.unwrap_or(default_preset);
                let client_deny =
                    Self::validate_names(client_cfg.deny.unwrap_or_default(), &all_tool_names)?;
                let client_enable =
                    Self::validate_names(client_cfg.enable.unwrap_or_default(), &all_tool_names)?;
                clients.insert(
                    client_id,
                    ResolvedClientConfig {
                        preset: client_preset,
                        deny: client_deny,
                        enable: client_enable,
                    },
                );
            }
        }

        Ok(Self {
            default_preset,
            default_deny,
            default_enable,
            clients,
            tool_map,
        })
    }

    /// Build a no-op filter (all tools enabled). Used when no `tools:`
    /// block exists in `nask.yaml`.
    #[must_use]
    pub fn all_enabled(annotations: &[ToolAnnotation]) -> Self {
        let tool_map: HashMap<String, bool> = annotations
            .iter()
            .map(|a| (a.name.clone(), a.destructive))
            .collect();
        Self {
            default_preset: ToolPreset::All,
            default_deny: HashSet::new(),
            default_enable: HashSet::new(),
            clients: HashMap::new(),
            tool_map,
        }
    }

    // ------------------------------------------------------------------
    // Query
    // ------------------------------------------------------------------

    /// Returns `true` when the named tool is enabled for `client_id`.
    ///
    /// `client_id` of `None` means "default config". The resolve order:
    /// 1. If client has an explicit enable entry → enabled
    /// 2. If client has an explicit deny entry → disabled
    /// 3. If client preset is `safe` and tool is destructive → disabled
    /// 4. Otherwise → enabled (all-write, all, or default)
    ///
    /// Always-enabled tools (`config`, `validate`, `vault_info`) are
    /// never disabled regardless of config — the caller enforces this by
    /// short-circuiting before calling `is_enabled`.
    #[must_use]
    pub fn is_enabled(&self, tool_name: &str, client_id: Option<&str>) -> bool {
        let cfg = client_id.and_then(|id| self.clients.get(id)).map_or(
            (
                &self.default_preset,
                &self.default_deny,
                &self.default_enable,
            ),
            |c| (&c.preset, &c.deny, &c.enable),
        );

        // Enable overrides everything.
        if cfg.2.contains(tool_name) {
            return true;
        }

        // Explicit deny.
        if cfg.1.contains(tool_name) {
            return false;
        }

        // Safe preset: deny destructive tools.
        if *cfg.0 == ToolPreset::Safe && self.tool_map.get(tool_name).copied().unwrap_or(false) {
            return false;
        }

        // AllWrite and All: everything enabled by default.
        true
    }

    /// All tool names that are enabled for the given client.
    #[must_use]
    pub fn enabled_tools(&self, client_id: Option<&str>) -> Vec<String> {
        self.tool_map
            .keys()
            .filter(|name| self.is_enabled(name, client_id))
            .cloned()
            .collect()
    }

    /// Returns `true` when the filter is a no-op (all tools enabled for
    /// all clients).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.default_preset == ToolPreset::All
            && self.default_deny.is_empty()
            && self.default_enable.is_empty()
            && self.clients.is_empty()
    }

    /// The number of known tools.
    #[must_use]
    pub fn tool_count(&self) -> usize {
        self.tool_map.len()
    }

    // ------------------------------------------------------------------
    // Reload (hot-reload)
    // ------------------------------------------------------------------

    /// Reload from a new config. Returns `true` when the effective enabled
    /// set changed for the default client (i.e. `listChanged` should fire).
    ///
    /// # Errors
    ///
    /// Returns [`ToolFilterError`] on validation failure; the old state is
    /// preserved on error (the reload is atomic — either fully applied or
    /// fully rejected).
    pub fn reload(&mut self, config: ToolGatingConfig) -> Result<bool, ToolFilterError> {
        let old_enabled: HashSet<String> = self.enabled_tools(None).into_iter().collect();

        let new_filter = Self::new(config, &self.annotations())?;

        let new_enabled: HashSet<String> = new_filter.enabled_tools(None).into_iter().collect();

        let changed = old_enabled != new_enabled;

        *self = new_filter;

        Ok(changed)
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------

    fn annotations(&self) -> Vec<ToolAnnotation> {
        self.tool_map
            .iter()
            .map(|(name, &destructive)| ToolAnnotation {
                name: name.clone(),
                destructive,
            })
            .collect()
    }

    fn validate_names(
        names: Vec<String>,
        known: &HashSet<&str>,
    ) -> Result<HashSet<String>, ToolFilterError> {
        for name in &names {
            if !known.contains(name.as_str()) {
                return Err(ToolFilterError::UnknownTool(name.clone()));
            }
        }
        Ok(names.into_iter().collect())
    }
}

// ---------------------------------------------------------------------------
// Retired-tool routes (config normalization)
// ---------------------------------------------------------------------------

/// Tool names retired by the surface consolidations, mapped to the
/// surviving tool that now owns their capability: `edit` (frontmatter,
/// link/wikilink, block elements, the relationships family, and the
/// line-surgery trio), `search` (the query pair), `elements` (the
/// element view reads — and the retired `list_elements` name itself),
/// `comments` (the comment reads), `read` (the doc reads and the
/// supersede/dependency edge lists), `list`, and `issue_update` (the
/// subtask toggle).
///
/// `tools:` config blocks referencing a retired name are FATAL at
/// startup; these routes power the sanctioned repair path —
/// `nask vault doctor fix` substitutes every retired name with its
/// capability successor so existing gating intent survives the change.
/// ONE table: downstream guards (the guide retired-name test)
/// iterate this, never a duplicated literal list.
pub const RETIRED_TOOL_ROUTES: &[(&str, &str)] = &[
    ("doc_frontmatter_set", "edit"),
    ("doc_frontmatter_set_json", "edit"),
    ("doc_frontmatter_remove", "edit"),
    ("doc_category_set", "edit"),
    ("doc_link_add", "edit"),
    ("doc_link_edit", "edit"),
    ("doc_link_remove", "edit"),
    ("doc_wikilink_add", "edit"),
    ("doc_wikilink_edit", "edit"),
    ("doc_wikilink_remove", "edit"),
    ("doc_section_add", "edit"),
    ("doc_section_move", "edit"),
    ("doc_section_delete", "edit"),
    ("doc_table_insert_row", "edit"),
    ("doc_table_insert_column", "edit"),
    ("doc_item_add", "edit"),
    ("doc_callout_add", "edit"),
    ("doc_codeblock_add", "edit"),
    ("doc_codeblock_edit", "edit"),
    ("doc_codeblock_remove", "edit"),
    ("doc_details_add", "edit"),
    ("doc_details_edit", "edit"),
    ("doc_details_remove", "edit"),
    ("doc_related_add", "edit"),
    ("doc_related_remove", "edit"),
    ("issue_related_add", "edit"),
    ("issue_related_remove", "edit"),
    ("doc_supersedes_add", "edit"),
    ("doc_supersedes_remove", "edit"),
    ("issue_supersedes_add", "edit"),
    ("issue_supersedes_remove", "edit"),
    ("doc_comment_add", "comments"),
    ("issue_comment_add", "comments"),
    // The line-surgery trio.
    ("doc_line_insert", "edit"),
    ("doc_line_replace", "edit"),
    ("doc_line_remove", "edit"),
    // The query pair maps to `search`'s scope param (docs/issues);
    // the CLI query verbs stay live porcelain.
    ("doc_query", "search"),
    ("issue_query", "search"),
    // The element LIST reads route per capability: the seven kind
    // leaves map to the ONE `elements(target, view, section?)` tool
    // (the view value is the route discriminator); the comment pair
    // maps to `comments` (its read op); the supersede pair and
    // `issue_deps_list` map to `read` (`view=meta` is their canonical
    // op — the edge frontmatter inventory). The CLI list verbs stay
    // live porcelain.
    ("doc_codeblock_list", "elements"),
    ("doc_details_list", "elements"),
    ("doc_link_list", "elements"),
    ("doc_wikilink_list", "elements"),
    ("doc_related_list", "elements"),
    ("issue_related_list", "elements"),
    ("issue_subtask_list", "elements"),
    ("doc_comment_list", "comments"),
    ("issue_comment_list", "comments"),
    ("doc_supersedes_list", "read"),
    ("issue_supersedes_list", "read"),
    ("issue_deps_list", "read"),
    // The retired tool name itself: a `tools:` config written against
    // the old element-surface name repairs to its successor.
    ("list_elements", "elements"),
    // The doc_read family maps to the `read` tool's `view` enum —
    // doc_read → full, doc_toc → toc, doc_section_read → section,
    // doc_table_rows → table, doc_links → links, and doc_category_get
    // + doc_frontmatter_get + doc_frontmatter_list → meta. The CLI
    // porcelain verbs stay live.
    ("doc_read", "read"),
    ("doc_toc", "read"),
    ("doc_section_read", "read"),
    ("doc_table_rows", "read"),
    ("doc_links", "read"),
    ("doc_category_get", "read"),
    ("doc_frontmatter_get", "read"),
    ("doc_frontmatter_list", "read"),
    // The two entity listings map to the ONE `list(kind: doc|issue)`
    // tool, and the subtask toggle is handled by `issue_update` as the
    // `subtask` op. The kind value is the route discriminator on the
    // list rows; the CLI porcelain verbs stay live.
    ("doc_list", "list"),
    ("issue_list", "list"),
    ("issue_subtask_set", "issue_update"),
];

/// The capability successor of a retired tool name, if it IS retired.
#[must_use]
pub fn retired_tool_route(name: &str) -> Option<&'static str> {
    RETIRED_TOOL_ROUTES
        .iter()
        .find(|(retired, _)| *retired == name)
        .map(|(_, successor)| *successor)
}

/// Substitute every retired name in a gating config with its route
/// successor. Returns the rewritten config plus one
/// human-readable note per substitution (`"<list> '<old>' -> '<new>'"`)
/// so callers report exactly what changed. Non-retired names — including
/// genuinely unknown ones — are left untouched (the loud-error posture
/// belongs to [`ToolFilter::new`], never to this rewrite).
#[must_use]
pub fn normalize_gating_config(mut config: ToolGatingConfig) -> (ToolGatingConfig, Vec<String>) {
    let mut notes = Vec::new();
    let mut substitute = |names: Vec<String>, label: &str| -> Vec<String> {
        names
            .into_iter()
            .map(|name| match retired_tool_route(&name) {
                Some(successor) => {
                    notes.push(format!("{label} '{name}' -> '{successor}'"));
                    successor.to_string()
                }
                None => name,
            })
            .collect::<Vec<_>>()
    };
    if let Some(deny) = config.deny.take() {
        let deny = substitute(deny, "deny");
        config.deny = Some(deny);
    }
    if let Some(enable) = config.enable.take() {
        let enable = substitute(enable, "enable");
        config.enable = Some(enable);
    }
    if let Some(clients) = config.clients.as_mut() {
        for client in clients.values_mut() {
            if let Some(deny) = client.deny.take() {
                client.deny = Some(substitute(deny, "client deny"));
            }
            if let Some(enable) = client.enable.take() {
                client.enable = Some(substitute(enable, "client enable"));
            }
        }
    }
    (config, notes)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// Unit tests live in the sibling file `src/tool_filter/tests.rs` (the
// test-placement policy: source bodies carry no test code beyond a
// ≤100-LOC micro-block; sibling modules get the same privacy via
// `use super::*`).
#[cfg(test)]
mod tests;
