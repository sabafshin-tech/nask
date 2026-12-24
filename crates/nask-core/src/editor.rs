// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Editor integration: the JSON Schema (Draft 7) for `nask.yaml` and
//! the `.vscode/settings.json` installer.
//!
//! Contract:
//! - The editor schema is STATIC per the config surface:
//!   it describes the shape of every block nask parses — keys, value
//!   shapes, enums — never vault-specific state. `doc_types:` overrides
//!   change the EFFECTIVE doc-type schema (`doc::load_schema`, served
//!   at `nask://schema` and enforced by conformance), NOT this
//!   document: the editor schema describes the `doc_types` entry shape
//!   (fields/sections + enums) and the `issue_fields` entry shape
//!   (a field-spec minus `kind: auto`), so any override
//!   the parser accepts also validates. `--print` needs no vault.
//! - Key/shape/enum coverage mirrors the parse code; every block's
//!   comment names its parse site. `additionalProperties` is `false` at
//!   the top level and in every namespace-closed block, because the
//!   parser and the registry-derived key walk reject an unknown key
//!   there; only the open-ended namespaces keep a tolerant child level.
//!   A schema that rejects configs nask accepts would be a bug.
//! - `--install` writes `.nask/nask-schema.json` (generated,
//!   overwritten) and merges `.vscode/settings.json`, preserving every
//!   other key and `yaml.schemas` mapping; a malformed settings file
//!   errors loudly naming the file. The mapping uses
//!   workspace-relative paths (`.nask/nask-schema.json` →
//!   `.nask/nask.yaml`) so a git-tracked settings.json stays
//!   machine-portable (yaml-language-server resolves relative schema
//!   paths against the workspace root).
//! - Distribution is CLI-only (the `completion` precedent): editor
//!   tooling is host-side, not an agent-facing knowledge-base
//!   operation — no MCP tool (`CLI_ONLY` in nask-mcp).

use std::fs;
use std::path::PathBuf;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::vault::Vault;

/// Errors from editor-schema installation.
#[derive(Debug, Error)]
pub enum EditorError {
    /// An I/O error occurred (schema file or settings write).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The generated schema could not be serialized (cannot happen with
    /// the hand-built document, kept for completeness).
    #[error("cannot serialize the nask.yaml JSON schema: {0}")]
    Serialize(String),
    /// `.vscode/settings.json` exists but does not parse as a JSON
    /// object (malformed, or an array/scalar).
    #[error("cannot parse {path} as a JSON object: {error}")]
    InvalidSettings {
        /// The settings file path (for error messages).
        path: String,
        /// Why the file is unusable.
        error: String,
    },
    /// `.vscode/settings.json` parses but its `yaml.schemas` value is
    /// not an object of schema → glob mappings.
    #[error(
        "yaml.schemas in {path} must be an object mapping schema paths to globs, found: {found}"
    )]
    InvalidSchemas {
        /// The settings file path (for error messages).
        path: String,
        /// What `yaml.schemas` actually holds.
        found: String,
    },
}

/// The relative (workspace-root-anchored) path of the generated schema
/// file inside a vault.
const SCHEMA_FILE: &str = ".nask/nask-schema.json";

/// The yaml.schemas glob the schema applies to.
const NASK_YAML_GLOB: &str = ".nask/nask.yaml";

/// The JSON Schema (Draft 7) for `nask.yaml` — the config file nask
/// actually reads.
///
/// The schema is a BUNDLED RESOURCE: `resources/schemas/nask-yaml.json`
/// is the single source of truth and is embedded at build time via
/// [`crate::resources::NASK_YAML_SCHEMA`]. The
/// resource is hand-maintained to mirror the parse code exactly (the
/// blocks are hand-rolled `serde_yaml::Mapping` walks, not serde
/// structs, so a schemars derive would describe a shape that does not
/// exist); tests validate a real nask.yaml against it with the
/// `jsonschema` crate.
///
/// Parse-site cross-references (JSON cannot hold comments; the resource
/// file itself is comment-free — these live here, next to the loader):
///
/// - `version` — written by `nask init` (`vault.rs` `init_inner`); not
///   read back by any loader.
/// - `prefix` — `vault.rs` `read_prefix`.
/// - `author` — `vault.rs` `author_config`.
/// - `projects` — `vault.rs` projects (multi-board).
/// - `paths` — `vault.rs` `read_paths`.
/// - `managed_paths` — `config.rs` `managed_paths_register` /
///   `managed_paths_fatals`.
/// - `archive` — `archive.rs` `ArchiveConfig::load_from_config` (rejects
///   unknown keys).
/// - `conformance` — `conformance.rs` `ConformanceConfig::load_from_config`;
///   severities accept the legacy `warning` alias.
/// - `doc_sections` — `doc_sections.rs` `DocSectionsConfig::load_from_config`.
/// - `index` — `vault.rs` `index_auto`.
/// - `lint` — `lint_block.rs` `parse_blocks_mode`.
/// - `tools` — `tool_filter.rs` `ToolGatingConfig`.
/// - `git_links` — `git_links.rs` `GitLinksYaml`.
/// - `status_fsm` / `status_custom` / `status_sequence` /
///   `status_exit_rules` — `workflow.rs` `StatusMachine::load_from_config`.
/// - `types` — `workflow.rs` `TypeMachine::load_from_config` (per-type
///   entries reject unknown keys).
/// - `doc_types` — `schema.rs` `SchemaConfig::load_from_config` (deny
///   unknown fields). Documents the ENTRY SHAPE, never concrete types.
/// - `issue_fields` — `schema.rs` `SchemaConfig::load_from_config`
///   (the `issue_fields:` block; kind `auto` rejected).
/// - `disabled_templates` — `template.rs` `disabled_templates_from_config`.
/// - `definitions.status` — `issue.rs` `IssueStatus::from_str`.
/// - `definitions.severity` — `conformance.rs` `RuleSeverity::parse`.
/// - `definitions.tool-preset` / `client-tools` — `tool_filter.rs`.
/// - `definitions.section-toggles` — `doc_sections.rs` `parse_toggles`.
/// - `definitions.doc-type-manifest` / `field-spec` /
///   `issue-field-spec` / `section-spec` — `schema.rs` (deny
///   unknown fields; `$comment` marks the runtime-only section-spec
///   bounds).
///
/// Static: takes no vault, no config — it describes the config surface,
/// not any vault's state. `additionalProperties` is `false` at the top
/// level and in every namespace-closed block, so the editor flags what
/// `nask config check` rejects; only the open-ended namespaces keep a
/// tolerant child level — a schema that rejects configs nask accepts
/// would be a bug.
///
/// # Panics
///
/// Panics when the bundled `nask-yaml.json` resource does not parse as
/// JSON. The resource is validated by CI (`resources_test` parses it and
/// `emitted_schema_is_byte_identical_to_the_bundled_resource` pins the
/// round-trip), so a panic here is a build-time bug, not a runtime
/// error.
#[must_use]
pub fn nask_yaml_json_schema() -> Value {
    // Loaded from the bundled resource. serde_json::Map is
    // a BTreeMap (no `preserve_order` feature), so parsing the resource
    // and re-serializing with `to_string_pretty` reproduces the same
    // byte stream `nask config schema --print` emitted before extraction —
    // `emitted_schema_is_byte_identical_to_the_bundled_resource` pins
    // the round-trip.
    #[expect(
        clippy::expect_used,
        reason = "the bundled nask-yaml.json resource is CI-validated; the schema accessor must stay infallible"
    )]
    {
        serde_json::from_str(crate::resources::NASK_YAML_SCHEMA)
            .expect("bundled nask-yaml.json must parse as JSON")
    }
}

/// Write `.nask/nask-schema.json` and merge the `yaml.schemas` mapping
/// into `<vault root>/.vscode/settings.json`, preserving every other
/// key and mapping. The schema file is generated and always
/// overwritten; settings.json is created when missing, and a malformed
/// existing file errors loudly naming the problem.
///
/// The mapping uses workspace-relative paths (`.nask/nask-schema.json`
/// → `.nask/nask.yaml`): settings.json lives at the vault root, so the
/// vault root is the workspace root for that file, and relative paths
/// keep a git-tracked settings.json machine-portable.
///
/// # Errors
///
/// [`EditorError::Io`] on write failures; [`EditorError::InvalidSettings`]
/// when an existing settings.json is not a parseable JSON object;
/// [`EditorError::InvalidSchemas`] when its `yaml.schemas` value is not
/// an object.
pub fn install_vscode_schema(vault: &Vault) -> Result<PathBuf, EditorError> {
    // 1. The generated schema file — always overwritten.
    let schema_file = vault.root.join(SCHEMA_FILE);
    let schema_text = serde_json::to_string_pretty(&nask_yaml_json_schema())
        .map_err(|error| EditorError::Serialize(error.to_string()))?;
    // Editor-schema install goes through the shared atomic
    // writer like every other file mutation.
    crate::edit_batch::write_atomic(&schema_file, &format!("{schema_text}\n"))?;

    // 2. Merge the mapping into .vscode/settings.json.
    let settings_dir = vault.root.join(".vscode");
    let settings_file = settings_dir.join("settings.json");
    let mut settings: Map<String, Value> = match fs::read_to_string(&settings_file) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| EditorError::InvalidSettings {
            path: settings_file.display().to_string(),
            error: error.to_string(),
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error.into()),
    };
    match settings.get_mut("yaml.schemas") {
        None => {
            let mut schemas = Map::new();
            schemas.insert(
                SCHEMA_FILE.to_string(),
                Value::String(NASK_YAML_GLOB.to_string()),
            );
            settings.insert("yaml.schemas".to_string(), Value::Object(schemas));
        }
        Some(Value::Object(schemas)) => {
            schemas.insert(
                SCHEMA_FILE.to_string(),
                Value::String(NASK_YAML_GLOB.to_string()),
            );
        }
        Some(other) => {
            return Err(EditorError::InvalidSchemas {
                path: settings_file.display().to_string(),
                found: serde_json::to_string(other).unwrap_or_else(|_| "unprintable".to_string()),
            });
        }
    }
    let settings_text = serde_json::to_string_pretty(&settings)
        .map_err(|error| EditorError::Serialize(error.to_string()))?;
    fs::create_dir_all(&settings_dir)?;
    // Settings merge rewrite goes through the shared atomic
    // writer (a torn settings.json would break the user's editor).
    crate::edit_batch::write_atomic(&settings_file, &format!("{settings_text}\n"))?;
    Ok(settings_file)
}
