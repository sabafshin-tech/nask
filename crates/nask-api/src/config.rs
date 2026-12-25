// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Config-surface result DTOs (`config list/get/effective/where/check`,
//! `config_set`).
//!
//! The CLI serializes these for `--json` and the MCP server serves the
//! same values as `structuredContent`, so field names match by
//! construction (parity by construction).

use std::path::Path;

use nask_core::graph::vault_relative_path;
use nask_core::vault::Vault;
use serde::Serialize;

/// One resolved registry row.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigEntryDto {
    /// The concrete dotted key.
    pub key: String,
    /// The domain grouping label.
    pub domain: String,
    /// The value-kind label.
    pub kind: String,
    /// The strictness label (`fatal` | `lenient` | `mixed`).
    pub strictness: String,
    /// The set-ability verdict label (`set` | `set-list` | `file` |
    /// `read-only` | `rejected`).
    pub set_ability: String,
    /// The rendered default, when the row has one; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// One-line effect description.
    pub effect: String,
    /// The env var that shadows the row, when one does; omitted when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Whether the key is present in the config file; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub present: bool,
    /// Where the value came from (`default` | `file` | `env`).
    pub source: String,
    /// The resolved value (env value when shadowed, else the file
    /// value); omitted when absent from both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The raw YAML rendering of the file value (block style); omitted
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// Whether the row has open-ended instances; omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub dynamic: bool,
}

impl From<&nask_core::config::ConfigEntryValue> for ConfigEntryDto {
    fn from(entry: &nask_core::config::ConfigEntryValue) -> Self {
        Self {
            key: entry.key.clone(),
            domain: entry.domain.to_string(),
            kind: entry.kind.to_string(),
            strictness: entry.strictness.to_string(),
            set_ability: entry.set_ability.to_string(),
            default: entry.default.clone(),
            effect: entry.effect.to_string(),
            env: entry.env.map(str::to_string),
            present: entry.present,
            source: entry.source.as_str().to_string(),
            value: entry.value.clone(),
            raw: entry.raw.clone(),
            dynamic: entry.dynamic,
        }
    }
}

/// `config get` result: the resolved row plus the config file's current
/// version token.
///
/// The envelope is a distinct struct, NOT the entry DTO: `config list`
/// serialises one entry per registry key (about a hundred), and a
/// `version` on the entry would stamp the token onto every one of them.
/// The row itself is flattened, so the get payload stays a superset of
/// the entry shape.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigGetResult {
    /// The resolved registry row.
    #[serde(flatten)]
    pub entry: ConfigEntryDto,
    /// The config file's current version token; a mutation takes it as
    /// its expectation.
    pub version: String,
}

impl From<&nask_core::config::ConfigGet> for ConfigGetResult {
    fn from(view: &nask_core::config::ConfigGet) -> Self {
        Self {
            entry: ConfigEntryDto::from(&view.entry),
            version: view.version.clone(),
        }
    }
}

/// `config list` result: every resolved row plus the unknown top-level
/// keys (`unrecognized`).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigListResult {
    /// Absolute path of the vault root.
    pub root: String,
    /// Vault-relative path of the config file.
    pub file: String,
    /// The current config version token.
    pub version: String,
    /// Every resolved registry row, registry order.
    pub entries: Vec<ConfigEntryDto>,
    /// Top-level file keys the registry does not know; omitted when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrecognized: Vec<String>,
}

/// One exit-rule row of the resolved status machine.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigExitRuleDto {
    /// The source status.
    pub status: String,
    /// The allowed target statuses.
    pub targets: Vec<String>,
}

/// The resolved status machine.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigWorkflowDto {
    /// `simple` (no `status_*` keys), `fsm`, `free` (`status_fsm:
    /// false`), or `invalid`.
    pub mode: String,
    /// Whether transition enforcement is on.
    pub fsm: bool,
    /// The transition sequence.
    pub sequence: Vec<String>,
    /// Custom statuses beyond the base set.
    pub custom: Vec<String>,
    /// Allowed targets per source status.
    pub exit_rules: Vec<ConfigExitRuleDto>,
}

/// The resolved archive policy.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigArchiveDto {
    /// The append-log format.
    pub format: String,
    /// Statuses that compact on write.
    pub archive_statuses: Vec<String>,
    /// Statuses that may materialize on edit.
    pub hydrate_statuses: Vec<String>,
    /// The dirty-ratio compaction trigger, when configured; omitted when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_dirty_ratio: Option<f64>,
    /// The maximum size in bytes of any single closed-log file; `0`
    /// disables rotation.
    pub segment_max_bytes: u64,
}

/// The resolved gating set.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigToolsDto {
    /// The configured preset, when one is set; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Explicitly denied tool names.
    pub deny: Vec<String>,
    /// Explicitly enabled tool names.
    pub enable: Vec<String>,
    /// Per-client block ids.
    pub clients: Vec<String>,
    /// Tool names enabled for the default client (floor included).
    pub enabled: Vec<String>,
    /// Tool names disabled for the default client.
    pub disabled: Vec<String>,
    /// The always-enabled recovery floor.
    pub always_enabled: Vec<String>,
}

/// `config effective` result: what the tools actually enforce.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigEffectiveResult {
    /// The resolved status machine.
    pub workflow: ConfigWorkflowDto,
    /// The resolved archive policy.
    pub archive: ConfigArchiveDto,
    /// The auto-indexing toggle.
    pub index_auto: bool,
    /// The graph staleness policy.
    pub graph_stale_policy: String,
    /// The embedded-block parser mode.
    pub lint_blocks: String,
    /// The resolved gating set.
    pub tools: ConfigToolsDto,
    /// The effective schema's doc-type names.
    pub doc_types: Vec<String>,
    /// The declared issue-field names.
    pub issue_fields: Vec<String>,
}

/// One shadowing environment variable.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigEnvVarDto {
    /// The variable name.
    pub name: String,
    /// The variable value.
    pub value: String,
}

/// `config where` result: discovery facts, env overrides, and the config
/// file's current version token.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigWhereResult {
    /// Absolute path of the vault root.
    pub root: String,
    /// Vault-relative path of the config file.
    pub file: String,
    /// Whether the config file exists.
    pub exists: bool,
    /// Set env vars that shadow config keys; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<ConfigEnvVarDto>,
    /// The config file's current version token.
    pub version: String,
}

/// `config check` result (and the MCP `config` tool's `check` action).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigCheckResult {
    /// The vault-relative checked file.
    pub file: String,
    /// Whether every loader accepts the file (`findings` is empty).
    pub ok: bool,
    /// The loader findings; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
}

/// `config set`/`unset`/`--add`/`--remove` result (the MCP `config_set`
/// tool's structured content).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ConfigSetResult {
    /// The concrete key written.
    pub key: String,
    /// The op performed (`set` | `unset` | `add` | `remove`).
    pub op: String,
    /// Whether the candidate differs from the current bytes; omitted
    /// when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub changed: bool,
    /// Whether this was a dry run (nothing written); omitted when false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub dry_run: bool,
    /// The previous value, when the key existed; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// The new value (the scalar or the list item), when applicable;
    /// omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// The version token after the write (the current token for a
    /// no-op or dry run).
    pub version: String,
    /// Vault-relative path of the config file.
    pub path: String,
}

impl ConfigSetResult {
    /// Map one config write result to the wire shape, projecting its path
    /// vault-relative.
    #[must_use]
    pub fn from_write(vault: &Vault, result: &nask_core::config_edit::ConfigWriteResult) -> Self {
        Self {
            key: result.key.clone(),
            op: result.op.clone(),
            changed: result.changed,
            dry_run: result.dry_run,
            old: result.old.clone(),
            new: result.new.clone(),
            version: result.version.clone(),
            path: vault_relative_path(vault, Path::new(&result.path)),
        }
    }
}

impl From<&nask_core::config::EffectiveConfig> for ConfigEffectiveResult {
    fn from(effective: &nask_core::config::EffectiveConfig) -> Self {
        Self {
            workflow: ConfigWorkflowDto {
                mode: effective.workflow.mode.clone(),
                fsm: effective.workflow.fsm,
                sequence: effective.workflow.sequence.clone(),
                custom: effective.workflow.custom.clone(),
                exit_rules: effective
                    .workflow
                    .exit_rules
                    .iter()
                    .map(|(status, targets)| ConfigExitRuleDto {
                        status: status.clone(),
                        targets: targets.clone(),
                    })
                    .collect(),
            },
            archive: ConfigArchiveDto {
                format: effective.archive.format.clone(),
                archive_statuses: effective.archive.archive_statuses.clone(),
                hydrate_statuses: effective.archive.hydrate_statuses.clone(),
                compact_dirty_ratio: effective.archive.compact_dirty_ratio,
                segment_max_bytes: effective.archive.segment_max_bytes,
            },
            index_auto: effective.index_auto,
            graph_stale_policy: effective.graph_stale_policy.clone(),
            lint_blocks: effective.lint_blocks.clone(),
            tools: ConfigToolsDto {
                preset: effective.tools.preset.clone(),
                deny: effective.tools.deny.clone(),
                enable: effective.tools.enable.clone(),
                clients: effective.tools.clients.clone(),
                enabled: effective.tools.enabled.clone(),
                disabled: effective.tools.disabled.clone(),
                always_enabled: effective.tools.always_enabled.clone(),
            },
            doc_types: effective.doc_types.clone(),
            issue_fields: effective.issue_fields.clone(),
        }
    }
}

impl ConfigWhereResult {
    /// Map a config discovery view to the wire shape, keeping the vault
    /// root absolute and projecting the config file vault-relative.
    #[must_use]
    pub fn from_view(vault: &Vault, where_is: &nask_core::config::ConfigWhere) -> Self {
        Self {
            root: where_is.root.display().to_string(),
            file: vault_relative_path(vault, &where_is.file),
            exists: where_is.exists,
            env: where_is
                .env
                .iter()
                .map(|(name, value)| ConfigEnvVarDto {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect(),
            version: where_is.version.clone(),
        }
    }
}

impl ConfigCheckResult {
    /// Map a config check result to the wire shape, projecting its file
    /// path vault-relative.
    #[must_use]
    pub fn from_check(vault: &Vault, check: &nask_core::config::ConfigCheck) -> Self {
        Self {
            file: vault_relative_path(vault, &check.file),
            ok: check.findings.is_empty(),
            findings: check.findings.clone(),
        }
    }
}

impl ConfigListResult {
    /// Map a config listing to the wire shape, keeping the vault root
    /// absolute and projecting the config file vault-relative.
    #[must_use]
    pub fn from_list(vault: &Vault, list: &nask_core::config::ConfigList) -> Self {
        Self {
            root: list.root.display().to_string(),
            file: vault_relative_path(vault, &list.file),
            version: list.version.clone(),
            entries: list.entries.iter().map(ConfigEntryDto::from).collect(),
            unrecognized: list.unrecognized.clone(),
        }
    }
}
