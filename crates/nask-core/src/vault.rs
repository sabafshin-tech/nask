// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Vault discovery and layout: `.nask/` (config, templates — the
//! side-split user-template layout `templates/docs/` +
//! `templates/issues/`), `index/` (auto-built full-text search index),
//! tracked) and `.nask/index/` (derived FTS state — gitignored).
//!
//! Contract:
//! - `.nask/` holds `nask.yaml` (config), `templates/` — all tracked
//!   in git. The doc-type schema is compiled into the binary
//!   (`resources/schemas/default.yaml`) and never written to disk
//!   (schema stays built-in-only).
//! - `.nask/index/` holds derived FTS state — gitignored, rebuildable.
//! - Docs and issues are plain Markdown, conventionally `docs/` and
//!   `issues/`, all part of one wikilink graph.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_yaml::{Mapping, Value};
use thiserror::Error;

/// The default id prefix used when the vault config records none.
pub const DEFAULT_PREFIX: &str = "NASK";

/// Errors produced by vault discovery and initialization.
#[derive(Debug, Error)]
pub enum VaultError {
    /// No `.nask/` directory found walking up from the start path.
    #[error("no nask vault found (no .nask/ directory)")]
    NotFound,
    /// `NASK_VAULT` is set but no vault was found at or above that path.
    #[error("NASK_VAULT is set, but no nask vault was found at or above {0}")]
    EnvVaultNotFound(PathBuf),
    /// An I/O error occurred.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The vault config (`nask.yaml`) is malformed.
    #[error("config error: {0}")]
    Config(String),
}

/// Resolved content-path configuration from `nask.yaml` `paths:` block
/// and `NASK_DOCS_DIR` / `NASK_ISSUES_DIR` env vars.
///
/// Both fields are optional: `None` means "use the default"
/// (`<root>/docs` or `<root>/issues`). Env vars are checked on each
/// call to `docs_dir()` / `issues_dir()` so they can be changed at
/// runtime; config paths are resolved during vault construction and
/// cached here.
#[derive(Debug, Clone, Default)]
pub struct PathsConfig {
    /// Absolute path for docs (resolved from config, or `None`).
    pub docs: Option<PathBuf>,
    /// Absolute path for issues (resolved from config, or `None`).
    pub issues: Option<PathBuf>,
}

/// A discovered or initialized Nask vault.
#[derive(Debug, Clone)]
pub struct Vault {
    /// The repository root that contains `.nask/`.
    pub root: PathBuf,
    /// The id prefix for generated doc/issue ids (vault config
    /// `prefix:`; defaults to [`DEFAULT_PREFIX`]).
    pub prefix: String,
    /// Resolved content paths from `nask.yaml` `paths:` block.
    /// `None` fields mean "use the default" (root-relative).
    pub paths: PathsConfig,
}

impl Vault {
    /// Walk up from `start` looking for a `.nask/` directory.
    ///
    /// The returned root is canonicalized when the discovered spelling
    /// carried `.` or `..` components, so a raw root form (for example
    /// `NASK_VAULT=<dir>/../<name>`) cannot leak into every path derived
    /// from the root; a clean spelling — relative, absolute, or
    /// symlinked — is returned byte-for-byte unchanged.
    ///
    /// # Errors
    ///
    /// [`VaultError::NotFound`] when no parent directory of `start`
    /// contains `.nask/`; [`VaultError`] config/IO variants when the
    /// found vault cannot be loaded.
    pub fn discover(start: &Path) -> Result<Vault, VaultError> {
        let mut dir = Some(start.to_path_buf());
        while let Some(candidate) = dir {
            if candidate.join(".nask").is_dir() {
                let root = normalized_root(candidate);
                let nask_yaml = root.join(".nask").join("nask.yaml");
                let prefix = read_prefix(&nask_yaml).unwrap_or_else(|| DEFAULT_PREFIX.to_string());
                let paths = read_paths(&nask_yaml, &root);
                let vault = Vault {
                    root,
                    prefix,
                    paths,
                };
                vault.validate_content_roots()?;
                vault.validate_managed_paths()?;
                return Ok(vault);
            }
            dir = candidate.parent().map(Path::to_path_buf);
        }
        Err(VaultError::NotFound)
    }

    /// Discover the vault honoring the `NASK_VAULT` environment variable:
    /// when set, discovery starts at that path (walking up from it as
    /// usual) instead of `start`. Exists so CI and scripts can pin a vault
    /// without changing directories; a set-but-invalid `NASK_VAULT` fails
    /// loudly ([`VaultError::EnvVaultNotFound`]) rather than silently
    /// falling back to cwd discovery. An empty or whitespace value is the
    /// common CI unset idiom and is treated as unset (falls back to cwd
    /// discovery).
    ///
    /// # Errors
    ///
    /// Same as [`Vault::discover`]; additionally
    /// [`VaultError::EnvVaultNotFound`] when `NASK_VAULT` is set to a
    /// path that is not a vault.
    pub fn discover_with_env(start: &Path) -> Result<Vault, VaultError> {
        match std::env::var_os("NASK_VAULT") {
            Some(raw) => {
                // Empty/whitespace NASK_VAULT is treated as unset: the
                // common CI idiom for "no pin", so discovery falls back to
                // walking up from `start` (post-review A4).
                if raw.to_string_lossy().trim().is_empty() {
                    return Self::discover(start);
                }
                let from = PathBuf::from(raw);
                // Relative NASK_VAULT paths resolve against the cwd.
                let from = if from.is_absolute() {
                    from
                } else {
                    match std::env::current_dir() {
                        Ok(cwd) => cwd.join(&from),
                        Err(_) => from,
                    }
                };
                match Self::discover(&from) {
                    Err(VaultError::NotFound) => Err(VaultError::EnvVaultNotFound(from)),
                    // A found-but-invalid vault keeps its own error: a
                    // broken config is not "no vault here", and the fatal
                    // must name the configuration that caused it.
                    outcome => outcome,
                }
            }
            None => Self::discover(start),
        }
    }

    /// Create a new vault skeleton at `root` (idempotent), running the
    /// simple workflow (the built-in default).
    ///
    /// Creates `.nask/nask.yaml` with ONLY `version` and `prefix` — the
    /// full built-in schema and defaults are compiled into the binary.
    /// No `.nask/schema.yaml` is written (schema stays
    /// built-in-only, never user-written). Use [`Vault::init_full`] /
    /// `nask init --write-full` to write the full config for discovery
    /// and editing, or [`Vault::init_with_workflow`] to pin the full FSM.
    ///
    /// Also creates `.nask/templates/` (with the `docs/` and `issues/`
    /// side subdirs), `.nask/index/`, and the scoped ignore files
    /// ([`crate::hygiene::write_scoped_ignores`] — one `.gitignore` per
    /// managed tree; the repository root is never touched). An existing
    /// vault keeps its stored configuration (re-init does not clobber).
    /// The returned vault carries the effective prefix.
    ///
    /// # Errors
    ///
    /// [`VaultError`] IO/config variants when the skeleton cannot be
    /// written or the resulting config cannot be loaded.
    pub fn init(root: &Path, prefix: &str) -> Result<Vault, VaultError> {
        Self::init_with_workflow(root, prefix, crate::workflow::InitWorkflow::Simple, false)
    }

    /// Create a new vault skeleton writing the FULL config (all blocks:
    /// status machine, types, archive, index, `doc_sections`) suitable
    /// for discovery and editing, with the simple default workflow.
    /// Still does NOT write `.nask/schema.yaml` (schema stays
    /// built-in-only). This is the `nask init --write-full` path.
    ///
    /// # Errors
    ///
    /// Same as [`Vault::init`].
    pub fn init_full(root: &Path, prefix: &str) -> Result<Vault, VaultError> {
        Self::init_with_workflow(root, prefix, crate::workflow::InitWorkflow::Simple, true)
    }

    /// Create a new vault skeleton with an explicit workflow choice and
    /// config verbosity (the `nask init --workflow simple|fsm` +
    /// `--write-full` path).
    ///
    /// - [`crate::workflow::InitWorkflow::Simple`] (the default): the compiled-in simple
    ///   workflow. Minimal init writes no `status_*` keys; full init
    ///   pins the simple block explicitly.
    /// - [`crate::workflow::InitWorkflow::Fsm`]: the full review-as-state FSM. Minimal
    ///   init writes the FSM `status_*` keys; full init adds every
    ///   other config block too.
    ///
    /// # Errors
    ///
    /// Same as [`Vault::init`].
    pub fn init_with_workflow(
        root: &Path,
        prefix: &str,
        workflow: crate::workflow::InitWorkflow,
        write_full: bool,
    ) -> Result<Vault, VaultError> {
        init_inner(root, prefix, workflow, write_full)
    }

    /// The status machine configured in `nask.yaml`. A vault without
    /// the `status_*` keys gets the built-in simple workflow; an
    /// explicit `status_fsm: true` selects the configured machine
    /// (the full FSM when the full sequence/exit-rules are written);
    /// an explicit `status_fsm: false` opts out (free-form transitions).
    /// Loading is per-call — the vault carries no cached config state.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when `status_fsm: true` but the sequence or
    /// exit rules are missing or malformed.
    pub fn status_machine(&self) -> Result<crate::workflow::StatusMachine, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        crate::workflow::StatusMachine::load_from_config(&text)
            .map_err(|error| VaultError::Config(error.to_string()))
    }

    /// The per-type machine registry configured in `nask.yaml` (the
    /// `types:` map, or the built-in default map when absent). Loading is
    /// per-call — the vault carries no cached config state.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when the `types:` map or the flat status
    /// machine is malformed.
    pub fn type_machine(&self) -> Result<crate::workflow::TypeMachine, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        crate::workflow::TypeMachine::load_from_config(&text)
            .map_err(|error| VaultError::Config(error.to_string()))
    }

    /// Pin the effective workflow configuration explicitly: when the
    /// vault has NO `status_*` keys (it is running the compiled-in
    /// simple default), append the explicit simple block to
    /// `.nask/nask.yaml` — preserving every existing byte and comment —
    /// and report `true`. A vault that already pins any `status_*` key
    /// is left untouched (`false`). This is the one-time, loud
    /// `nask doctor --fix` backfill: after it runs, the vault's behavior
    /// does not depend on an ambient default.
    ///
    /// # Errors
    ///
    /// [`VaultError::Io`] when the config cannot be read or written.
    pub fn pin_workflow_config(&self) -> Result<bool, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let mut text = fs::read_to_string(&nask_yaml)?;
        if crate::workflow::has_explicit_status_config(&text) {
            return Ok(false);
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&crate::workflow::simple_status_config_text());
        crate::edit_batch::write_atomic(&nask_yaml, &text)?;
        Ok(true)
    }

    /// The archive configuration from `nask.yaml` (the `archive:` key:
    /// JSONL append log, compact statuses, hydrate policy). Loading is
    /// per-call — the vault carries no cached config state. A missing
    /// `archive:` key yields the machine-derived defaults (jsonl /
    /// `[closed]` / all-hydrate).
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when the `archive:` mapping is malformed or
    /// carries an unknown key.
    pub fn archive_config(&self) -> Result<crate::archive::ArchiveConfig, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        crate::archive::ArchiveConfig::load_from_config(&text)
            .map_err(|error| VaultError::Config(error.to_string()))
    }

    /// The doc-conformance configuration from `nask.yaml` (the
    /// `conformance:` block: per-rule severities for the SECTIONS and
    /// FRONTMATTER rules plus the strict extra-section policy). Loading
    /// is per-call — the vault carries no cached config state. A missing
    /// block yields the defaults (sections/frontmatter errors, empty
    /// sections warnings, extra sections allowed).
    #[must_use]
    pub fn conformance_config(&self) -> crate::conformance::ConformanceConfig {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        crate::conformance::ConformanceConfig::load_from_config(&text)
    }

    /// The write-time artifact policy from `nask.yaml`
    /// (`conformance.writes`: `report` | `block`). Loading is per-call —
    /// the vault carries no cached config state. A missing key yields the
    /// frictionless default ([`crate::conformance::ConformanceWrites::Report`]);
    /// an unknown value errors loudly (a typo'd opt-in must never
    /// silently fall back, the `lint.blocks` policy).
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when `conformance.writes` holds an unknown
    /// or non-string value.
    pub fn conformance_writes_mode(
        &self,
    ) -> Result<crate::conformance::ConformanceWrites, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        let Ok(mapping): Result<Mapping, _> = serde_yaml::from_str(&text) else {
            return Ok(crate::conformance::ConformanceWrites::Report);
        };
        let Some(block) = mapping
            .get(Value::String("conformance".to_string()))
            .and_then(Value::as_mapping)
        else {
            return Ok(crate::conformance::ConformanceWrites::Report);
        };
        match block.get(Value::String("writes".to_string())) {
            None => Ok(crate::conformance::ConformanceWrites::Report),
            Some(Value::String(value)) => crate::conformance::ConformanceWrites::parse(value)
                .ok_or_else(|| {
                    VaultError::Config(format!(
                        "conformance.writes must be report or block, found: {value}"
                    ))
                }),
            Some(other) => Err(VaultError::Config(format!(
                "conformance.writes must be a string, found: {}",
                serde_yaml::to_string(other).unwrap_or_default().trim()
            ))),
        }
    }

    /// The dependency close-guard policy from `nask.yaml`
    /// (`deps.close_gating`: `off` | `report` | `block`). Loading is
    /// per-call — the vault carries no cached config state. A missing
    /// key yields the default ([`crate::close_guard::CloseGating::Off`]);
    /// a malformed `deps:` block (the bad-indent slip parses the block
    /// itself to null), an unknown key inside `deps`, a guard-shaped key (the
    /// guard key's exact name, a case/separator variant, or a close spelling)
    /// anywhere but `deps.close_gating` — including under a misspelled block
    /// name such as `dependencies:` — or an unknown `deps.close_gating` value
    /// errors loudly (a typo'd opt-in must never silently fall back, the
    /// `conformance.writes` policy).
    ///
    /// The runtime loudness is scoped to this key because the guard gates
    /// a write: refusing beats falling open. The sibling block accessors
    /// keep their documented tolerant contracts (a malformed value yields
    /// their defaults), and the vault-wide report for every known block
    /// lives on the health surfaces — `config check` and `vault doctor`
    /// (both read [`crate::config::block_shape_findings`] and
    /// [`crate::config::block_key_findings`]).
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when `deps` is not a mapping, when the
    /// `deps` block carries an unknown key or the guard key sits outside
    /// the one valid path, or when `deps.close_gating` holds an unknown or
    /// non-string value.
    pub fn close_gating(&self) -> Result<crate::close_guard::CloseGating, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        let Ok(mapping): Result<Mapping, _> = serde_yaml::from_str(&text) else {
            return Ok(crate::close_guard::CloseGating::Off);
        };
        let deps_block = mapping.get(Value::String("deps".to_string()));
        // A malformed block shape is the more fundamental refusal.
        let block = match deps_block {
            Some(value) => Some(
                value
                    .as_mapping()
                    .ok_or_else(|| VaultError::Config("deps: must be a mapping".to_string()))?,
            ),
            None => None,
        };
        // The key half of the loud posture: a misnamed or misplaced opt-in
        // (`deps: {close_gatting: block}`, a stray top-level
        // `close_gating:`) must not fall open.
        let placements = crate::config::deps_key_findings(&text);
        if !placements.is_empty() {
            return Err(VaultError::Config(placements.join("; ")));
        }
        let Some(block) = block else {
            return Ok(crate::close_guard::CloseGating::Off);
        };
        match block.get(Value::String("close_gating".to_string())) {
            None => Ok(crate::close_guard::CloseGating::Off),
            Some(Value::String(value)) => {
                crate::close_guard::CloseGating::parse(value).ok_or_else(|| {
                    VaultError::Config(format!(
                        "deps.close_gating must be off, report, or block, found: {value}"
                    ))
                })
            }
            Some(other) => Err(VaultError::Config(format!(
                "deps.close_gating must be a string, found: {}",
                serde_yaml::to_string(other).unwrap_or_default().trim()
            ))),
        }
    }

    /// The declared user issue fields from `nask.yaml` (the
    /// `issue_fields:` block): additive over the fixed
    /// issue core — new fields only; frozen-core names and `kind: auto`
    /// are rejected loudly at parse time. Loading is per-call — the
    /// vault carries no cached config state. A missing block yields no
    /// declared fields.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when the block is malformed (unknown kind
    /// [`VaultError::Config`] when the block is malformed (unknown kind
    /// or `field_type`, a frozen-core name, or `kind: auto`).
    pub fn issue_fields_config(
        &self,
    ) -> Result<std::collections::BTreeMap<String, crate::schema::FieldSpec>, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        crate::schema::SchemaConfig::load_from_config(&text)
            .map(|config| config.issue_fields)
            .map_err(|error| VaultError::Config(error.to_string()))
    }

    /// The declared issue enum fields from `nask.yaml` (the
    /// `issue_fields:` entries carrying a non-empty closed value set),
    /// keyed by field name. The declaration order is the rank order
    /// (first = highest). Loading is per-call — the vault carries no
    /// cached config state.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when the `issue_fields:` block is
    /// malformed (the [`Vault::issue_fields_config`] errors).
    pub fn declared_enum_fields(
        &self,
    ) -> Result<std::collections::BTreeMap<String, crate::schema::EnumField>, VaultError> {
        self.issue_fields_config()
            .map(|fields| crate::schema::declared_enum_fields(&fields))
    }

    /// The built-in doc-section configuration from `nask.yaml` (the
    /// `doc_sections:` block: per doc type, which auto sections —
    /// `history`, `comments`, `related` — and doc-format toggles — `toc`,
    /// `numbering` — are enabled). Loading is per-call — the vault
    /// carries no cached config state. A missing `doc_sections:` key
    /// yields the built-in defaults (`history` / `comments` / `related`
    /// on, `toc` / `numbering` off, `protocol` / `research-brief`
    /// history off). A per-type block is a sparse override over the
    /// resolved `default`.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when the `doc_sections:` mapping is
    /// malformed, carries an unknown section key or a non-boolean
    /// toggle, or names a doc type that is not in the effective doc
    /// schema (a built-in type or one declared under `doc_types:`).
    pub fn doc_sections_config(
        &self,
    ) -> Result<crate::doc_sections::DocSectionsConfig, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        let known_types = crate::config::vault_doc_type_names(self, &text);
        crate::doc_sections::DocSectionsConfig::load_from_config_with_known_types(
            &text,
            known_types.as_ref(),
        )
        .map_err(|error| VaultError::Config(error.to_string()))
    }
    /// The auto-indexing toggle from `nask.yaml` (the `index:` block:
    /// `auto: bool`). Loading is per-call — the vault carries no cached
    /// config state. A missing `index:` block or key yields the default
    /// `true` (auto-indexing on — the current behavior); a non-boolean
    /// value errors loudly (a typo'd opt-in must never silently fall
    /// back, same policy as `lint.blocks`).
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when `index.auto` holds a non-boolean
    /// value.
    pub fn index_auto(&self) -> Result<bool, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        let Ok(mapping): Result<Mapping, _> = serde_yaml::from_str(&text) else {
            return Ok(true);
        };
        let Some(block) = mapping
            .get(Value::String("index".to_string()))
            .and_then(Value::as_mapping)
        else {
            return Ok(true);
        };
        match block.get(Value::String("auto".to_string())) {
            None => Ok(true),
            Some(Value::Bool(value)) => Ok(*value),
            Some(other) => Err(VaultError::Config(format!(
                "index.auto must be a boolean, found: {}",
                serde_yaml::to_string(other).unwrap_or_default().trim()
            ))),
        }
    }
    /// The graph cache's staleness policy from `nask.yaml` (the
    /// `graph:` block: `stale_policy: rebuild | notify | off`). Loading
    /// is per-call — the vault carries no cached config state. A missing
    /// `graph:` block or key yields the default
    /// [`crate::graph::StalePolicy::Rebuild`] (always-fresh — the
    /// pre-cache contract); an unknown value errors loudly (a typo'd
    /// opt-in must never silently fall back, same policy as
    /// `index.auto`/`lint.blocks`). The tri-state enum shape is shared
    /// with `index.stale_policy` so index and graph keep one
    /// policy vocabulary.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when `graph.stale_policy` holds an unknown
    /// or non-string value.
    pub fn graph_stale_policy(&self) -> Result<crate::graph::StalePolicy, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        let Ok(mapping): Result<Mapping, _> = serde_yaml::from_str(&text) else {
            return Ok(crate::graph::StalePolicy::Rebuild);
        };
        let Some(block) = mapping
            .get(Value::String("graph".to_string()))
            .and_then(Value::as_mapping)
        else {
            return Ok(crate::graph::StalePolicy::Rebuild);
        };
        match block.get(Value::String("stale_policy".to_string())) {
            None => Ok(crate::graph::StalePolicy::Rebuild),
            Some(Value::String(value)) => {
                crate::graph::StalePolicy::parse(value).map_err(|error| {
                    // Carry the policy MESSAGE, not the
                    // `GraphError` wrapper — the graph caller re-wraps the
                    // VaultError in `GraphError::Config`, so stringifying the
                    // wrapped error here produced a doubled
                    // `config error: graph config:` prefix.
                    let message = match error {
                        crate::graph::GraphError::Config(message) => message,
                        other => other.to_string(),
                    };
                    VaultError::Config(message)
                })
            }
            Some(other) => Err(VaultError::Config(format!(
                "graph.stale_policy must be a string, found: {}",
                serde_yaml::to_string(other).unwrap_or_default().trim()
            ))),
        }
    }
    /// The embedded-block parser mode from `nask.yaml` (`lint.blocks:`:
    /// `strict` | `heuristic`). Loading is per-call — the vault carries
    /// no cached config state. A missing key yields the
    /// [`crate::lint_block::BlockParserMode::Heuristic`] default; an
    /// unknown value errors loudly (a typo'd opt-in must never silently
    /// fall back to the heuristic path).
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when `lint.blocks` holds an unknown value.
    pub fn lint_blocks_mode(&self) -> Result<crate::lint_block::BlockParserMode, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        // Typed channel end-to-end: BlockError renders the
        // same prose the String channel carried, then joins VaultError.
        crate::lint_block::parse_blocks_mode(&text)
            .map_err(|error| VaultError::Config(error.to_string()))
    }

    /// The tool-gating configuration from `nask.yaml` (`tools:` block).
    /// Loading is per-call — the vault carries no cached config state.
    /// A missing `tools:` block yields the default (all tools enabled).
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] when the `tools:` block is malformed
    /// (non-mapping value at `tools:` or deserialization failure).
    pub fn tool_gating_config(&self) -> Result<crate::tool_filter::ToolGatingConfig, VaultError> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
        // The tools: block is optional — default to empty config.
        let Ok(mapping): Result<Mapping, _> = serde_yaml::from_str(&text) else {
            return Ok(crate::tool_filter::ToolGatingConfig::default());
        };
        let Some(tools_block) = mapping.get(Value::String("tools".to_string())) else {
            return Ok(crate::tool_filter::ToolGatingConfig::default());
        };
        // Reject non-mapping `tools:` values.
        let tools_mapping = tools_block
            .as_mapping()
            .ok_or_else(|| VaultError::Config("tools: must be a mapping".to_string()))?;
        // Re-serialize the block and deserialize into our typed struct.
        let tools_yaml = serde_yaml::to_string(tools_mapping)
            .map_err(|e| VaultError::Config(format!("tools: {e}")))?;
        serde_yaml::from_str(&tools_yaml).map_err(|e| VaultError::Config(format!("tools: {e}")))
    }

    /// Docs directory. Precedence: `NASK_DOCS_DIR` env > `nask.yaml`
    /// `paths.docs` > default `<root>/docs`. Relative paths (config and
    /// env) resolve against [`Vault::root`]. Checked every call so env
    /// var changes take effect at runtime. The resolved pair is
    /// validated against the vault root at discovery
    /// (`Vault::validate_content_roots`); a vault
    /// constructed directly must pass the same validation for its scan
    /// surfaces (the graph scan re-checks).
    #[must_use]
    pub fn docs_dir(&self) -> PathBuf {
        if let Some(p) = Self::resolve_env_path("NASK_DOCS_DIR", &self.root) {
            return p;
        }
        if let Some(ref p) = self.paths.docs {
            return p.clone();
        }
        self.root.join("docs")
    }

    /// Issues directory. Precedence: `NASK_ISSUES_DIR` env > `nask.yaml`
    /// `paths.issues` > default `<root>/issues`. Relative paths (config
    /// and env) resolve against [`Vault::root`]. Checked every call so
    /// env var changes take effect at runtime. The archive (`.archive/`)
    /// lives under this directory.
    #[must_use]
    pub fn issues_dir(&self) -> PathBuf {
        if let Some(p) = Self::resolve_env_path("NASK_ISSUES_DIR", &self.root) {
            return p;
        }
        if let Some(ref p) = self.paths.issues {
            return p.clone();
        }
        self.root.join("issues")
    }

    /// Validate the resolved content roots (env-aware) against the vault
    /// root: root-as-docs/issues and overlapping docs/issues trees cannot
    /// produce sound scan keys — an empty relative key yields
    /// leading-slash paths and swallows sibling trees; overlapping roots
    /// scan and count one file twice. Discovery rejects
    /// such a vault loudly; the graph scan re-runs the same check so a
    /// directly constructed vault, or one whose env changed after
    /// discovery, can never produce malformed keys either.
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] naming the offending configuration.
    fn validate_content_roots(&self) -> Result<(), VaultError> {
        match content_roots_error(&self.root, &self.docs_dir(), &self.issues_dir()) {
            Some(message) => Err(VaultError::Config(message)),
            None => Ok(()),
        }
    }

    /// Reject an unsound `managed_paths:` register at load: the vault does
    /// not open, because the configuration is wrong.
    ///
    /// The register's filesystem-state half is deliberately NOT checked
    /// here — a deleted or moved file is a finding on the surfaces that
    /// report it, because a load error would take the repair surface down
    /// with it. See [`crate::config::managed_path_findings`].
    ///
    /// # Errors
    ///
    /// [`VaultError::Config`] naming every register fatal, in register
    /// order.
    fn validate_managed_paths(&self) -> Result<(), VaultError> {
        let text =
            fs::read_to_string(self.root.join(".nask").join("nask.yaml")).unwrap_or_default();
        let fatals = crate::config::managed_paths_fatal_lines(self, &text);
        if fatals.is_empty() {
            Ok(())
        } else {
            Err(VaultError::Config(fatals.join("; ")))
        }
    }

    /// Derived index state lives at `<root>/.nask/index` (gitignored).
    #[must_use]
    pub fn index_dir(&self) -> PathBuf {
        self.root.join(".nask/index")
    }

    /// The schema file at `<root>/.nask/schema.yaml`.
    #[must_use]
    pub fn schema_path(&self) -> PathBuf {
        self.root.join(".nask/schema.yaml")
    }

    /// The `author:` value from `<root>/.nask/nask.yaml`, when
    /// configured (a non-empty string). The second stage of the author
    /// chain ([`crate::author::resolve`]): `NASK_ACTOR` → `author:` → git
    /// identity. A missing, malformed, or empty value is `None` — the
    /// chain falls through to the git identity, never to the OS user.
    pub fn author_config(&self) -> Option<String> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(nask_yaml).ok()?;
        let mapping: Mapping = serde_yaml::from_str(&text).ok()?;
        mapping
            .get(Value::String("author".to_string()))
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty())
    }

    /// The `projects:` list from `nask.yaml` (multi-board).
    /// When present (a non-empty list of project name strings), multi-board
    /// mode is active: `project` is required on issue create, the layout
    /// is `issues/<project>/<status>/`, and archives are per-project.
    /// When absent or empty, `None` — single-board mode.
    ///
    /// Loading is per-call — the vault carries no cached config state.
    /// A non-list value or an empty string entry errors loudly.
    #[must_use]
    pub fn projects(&self) -> Option<Vec<String>> {
        let nask_yaml = self.root.join(".nask").join("nask.yaml");
        let text = fs::read_to_string(nask_yaml).ok()?;
        let mapping: Mapping = serde_yaml::from_str(&text).ok()?;
        let projects = mapping.get(Value::String("projects".to_string()))?;
        let list = projects.as_sequence()?;
        let names: Vec<String> = list
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .collect();
        if names.is_empty() { None } else { Some(names) }
    }

    // ── path-resolution helpers ─────────────────────────────────

    /// Resolve an env var to an absolute path. Relative values resolve
    /// against `root`. An unset or whitespace-only value returns `None`
    /// (the common CI unset idiom, same policy as `NASK_VAULT`).
    fn resolve_env_path(var: &str, root: &Path) -> Option<PathBuf> {
        let raw = std::env::var_os(var)?;
        let trimmed = raw.to_string_lossy();
        if trimmed.trim().is_empty() {
            return None;
        }
        let p = PathBuf::from(trimmed.as_ref());
        Some(if p.is_absolute() { p } else { root.join(&p) })
    }
}

// ── private helpers ──────────────────────────────────────────────────

/// The discovered root in one shared form: canonicalized (and stripped
/// of a Windows verbatim prefix) when the caller's spelling carried `.`
/// or `..` components, and returned byte-for-byte unchanged otherwise.
/// Normalizing here keeps every path derived from the root free of
/// lexical noise, so all resolution seams (target, doc, index, graph)
/// compare and re-address the same spelling. A clean spelling — even a
/// symlinked or relative one — is never rewritten.
fn normalized_root(candidate: PathBuf) -> PathBuf {
    if !candidate
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return candidate;
    }
    fs::canonicalize(&candidate)
        .map(|canonical| crate::target::normalize_verbatim(&canonical))
        .unwrap_or(candidate)
}

/// Shared vault-skeleton creation: writes `nask.yaml` (minimal or full)
/// for the chosen workflow, creates directories, and appends the
/// gitignore sections. Never writes `.nask/schema.yaml` (schema stays
/// built-in-only).
fn init_inner(
    root: &Path,
    prefix: &str,
    workflow: crate::workflow::InitWorkflow,
    write_full: bool,
) -> Result<Vault, VaultError> {
    let nask_dir = root.join(".nask");
    fs::create_dir_all(nask_dir.join("templates").join("docs"))?;
    fs::create_dir_all(nask_dir.join("templates").join("issues"))?;
    fs::create_dir_all(nask_dir.join("index"))?;

    let nask_yaml = nask_dir.join("nask.yaml");
    if !nask_yaml.exists() {
        let prefix_yaml = serde_yaml::to_string(prefix).unwrap_or_default();
        let content = if write_full {
            // The full-config skeleton (documentation comments included)
            // ships under resources/misc/init-config-full.tmpl
            // ([`crate::resources::INIT_CONFIG_FULL`]) — nothing inline.
            // The `types:`/`archive:` fragment is machine-derived
            // the chosen workflow's archive policy,
            // never the static compiled block.
            let (machine, custom, sequence, exit_rules) = match workflow {
                crate::workflow::InitWorkflow::Simple => (
                    crate::workflow::default_simple(),
                    crate::workflow::SIMPLE_CUSTOM,
                    crate::workflow::SIMPLE_SEQUENCE,
                    crate::workflow::SIMPLE_EXIT_RULES,
                ),
                crate::workflow::InitWorkflow::Fsm => (
                    crate::workflow::default_fsm(),
                    crate::workflow::DEFAULT_CUSTOM,
                    crate::workflow::DEFAULT_SEQUENCE,
                    crate::workflow::DEFAULT_EXIT_RULES,
                ),
            };
            let config_fragment = crate::workflow::default_config_fragment(&machine);
            format!(
                include_str!("../resources/misc/init-config-full.tmpl"),
                custom,
                sequence,
                exit_rules,
                config_fragment,
                prefix_yaml = prefix_yaml,
            )
        } else {
            // Minimal init: version + prefix only (template under
            // resources/misc/init-config-minimal.tmpl). The simple
            // default is compiled in (no status keys); the full FSM is
            // pinned by explicit keys via `--workflow fsm`.
            let status_block = match workflow {
                crate::workflow::InitWorkflow::Simple => String::new(),
                crate::workflow::InitWorkflow::Fsm => {
                    format!("\n{}", crate::workflow::fsm_status_config_text().trim_end())
                }
            };
            format!(
                include_str!("../resources/misc/init-config-minimal.tmpl"),
                prefix_yaml = prefix_yaml,
                status_block = status_block,
            )
        };
        // Config init writes go through the shared atomic
        // writer like every other file mutation.
        crate::edit_batch::write_atomic(&nask_yaml, &content)?;
    }

    // A `.`/`..`-spelled root is canonicalized once the skeleton exists
    // (canonicalization needs the directories on disk), so the returned
    // vault shares one clean spelling with discovery.
    let root = normalized_root(root.to_path_buf());
    let nask_yaml = root.join(".nask").join("nask.yaml");

    // schema.yaml is intentionally NEVER written — schema stays
    // built-in-only (minimal init). The
    // built-in DocSchema from resources/schemas/default.yaml is
    // always used; any schema.yaml on disk is ignored.

    let stored_prefix = read_prefix(&nask_yaml).unwrap_or_else(|| prefix.to_string());
    let paths = read_paths(&nask_yaml, &root);
    let vault = Vault {
        root,
        prefix: stored_prefix,
        paths,
    };
    vault.validate_content_roots()?;
    vault.validate_managed_paths()?;

    // Scoped ignore files: one `.gitignore` per managed tree,
    // never the repository root. A missing tree is skipped with a warning
    // — the ignore writer never creates trees; `nask doctor --fix`
    // reconciles the files once the tree exists. A file that cannot be
    // read is left untouched, loudly; a stale nask section is replaced
    // and announced on stderr.
    for note in crate::hygiene::write_scoped_ignores(&vault)? {
        match &note.outcome {
            crate::hygiene::ScopedWrite::TreeMissing => {
                let tree = note.path.parent().unwrap_or_else(|| Path::new(""));
                eprintln!(
                    "nask: tree missing ({}) — skipped writing {}; create the tree and run \
                     nask vault doctor fix",
                    tree.display(),
                    note.path.display()
                );
            }
            crate::hygiene::ScopedWrite::Unreadable(error) => {
                eprintln!(
                    "nask: cannot read {} ({error}) — no bytes were written",
                    note.path.display()
                );
            }
            crate::hygiene::ScopedWrite::Replaced => {
                eprintln!(
                    "nask: replaced the nask section in {} with the current section",
                    note.path.display()
                );
            }
            _ => {}
        }
    }
    Ok(vault)
}

/// Read the `prefix:` value from a vault's `nask.yaml`. `None` when the
/// file is missing, unparseable, or has no prefix key (vaults initialized
/// before prefixes were persisted default to [`DEFAULT_PREFIX`]).
fn read_prefix(nask_yaml: &Path) -> Option<String> {
    let text = fs::read_to_string(nask_yaml).ok()?;
    let mapping: Mapping = serde_yaml::from_str(&text).ok()?;
    mapping
        .get(Value::String("prefix".to_string()))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The loud rejection of an unsound content-root configuration,
/// shared by discovery ([`Vault::validate_content_roots`])
/// and the graph scan seam ([`crate::graph::scan_roots`]): `None` when
/// the roots are sound, `Some(message)` naming the offending
/// configuration otherwise.
///
/// Rejected shapes:
/// - a root that IS the vault root (empty relative scan keys →
///   leading-slash paths, sibling trees swallowed);
/// - identical docs and issues roots (one file scanned twice);
/// - nested roots (a file under the child tree scanned and counted as
///   both a doc and an issue).
///
/// The comparison uses each root's canonical form when it exists —
/// symlinks resolve and `.`/`..` spelling folds — falling back to a
/// lexical `.`/`..` fold for a root that does not exist yet (a
/// configured tree is allowed to be missing). Path spelling alone can
/// therefore never evade the checks.
pub(crate) fn content_roots_error(root: &Path, docs: &Path, issues: &Path) -> Option<String> {
    let root_form = comparison_form(root);
    let docs_form = comparison_form(docs);
    let issues_form = comparison_form(issues);
    let docs_display = crate::graph::vault_relative_from_root(root, docs);
    let issues_display = crate::graph::vault_relative_from_root(root, issues);
    if docs_form == root_form {
        return Some(format!(
            "paths.docs resolves to the vault root ({}): docs must be a dedicated directory — remove the key or point it at a subdirectory (e.g. docs)",
            root.display()
        ));
    }
    if issues_form == root_form {
        return Some(format!(
            "paths.issues resolves to the vault root ({}): issues must be a dedicated directory — remove the key or point it at a subdirectory (e.g. issues)",
            root.display()
        ));
    }
    if docs_form == issues_form {
        return Some(format!(
            "paths.docs and paths.issues resolve to the same directory ({docs_display}): they must be distinct trees"
        ));
    }
    if docs_form.starts_with(&issues_form) || issues_form.starts_with(&docs_form) {
        return Some(format!(
            "paths.docs ({docs_display}) and paths.issues ({issues_display}) overlap: content roots must not nest — a file would be scanned and counted as both a doc and an issue"
        ));
    }
    None
}

/// The comparison form of one content root for the reject checks: the
/// canonicalized path when the root exists (symlinks resolved, `.`/`..`
/// folded), else a purely lexical `.`/`..` fold.
///
/// This is the ONE filesystem canonicalisation primitive: `fs::canonicalize`
/// resolves every component with its own probe, so a caller that runs it per
/// file buys that probe per file. Callers that compare a whole tree build
/// their comparison forms once (see [`crate::storage::StorageRoots`]).
pub(crate) fn comparison_form(path: &Path) -> PathBuf {
    canonical_probe::bump();
    fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path))
}

/// The test-only per-thread count of comparison-form calls — test
/// observability for the walk's cost class: a content walk must build its
/// comparison forms a constant number of times, never once per file, so the
/// counter stays flat as the tree grows. `#[doc(hidden)] pub` test
/// observability (mirroring the graph's read probe), not a public contract.
/// Thread-local for the same reason as the graph probes: libtest runs
/// `#[test]` fns concurrently, and a process-global counter would leak
/// another test's calls into this test's delta.
#[doc(hidden)]
pub mod canonical_probe {
    use std::cell::Cell;

    thread_local! {
        static CALLS: Cell<usize> = const { Cell::new(0) };
    }

    /// Count one comparison-form call on the calling thread.
    pub fn bump() {
        CALLS.with(|count| count.set(count.get() + 1));
    }

    /// Zero the calling thread's counter.
    pub fn reset() {
        CALLS.with(|count| count.set(0));
    }

    /// The calling thread's comparison-form call count since the last reset.
    #[must_use]
    pub fn count() -> usize {
        CALLS.with(Cell::get)
    }
}

/// Fold `.` components away and resolve `..` against the preceding
/// normal component, without touching the filesystem — the fallback
/// comparison form for roots that do not exist yet. A leading `..`
/// (a relative path above its base) is kept verbatim.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_)))
                {
                    normalized.pop();
                } else {
                    normalized.push(component.as_os_str());
                }
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

/// Read the `paths:` block from `nask.yaml` and resolve each path
/// (absolute as-is, relative against `root`). Missing `paths:` block or
/// missing keys yield `None` for that field (default). A non-mapping
/// `paths:` value is silently ignored (defaults survive).
///
/// Relative paths that contain `..` (parent-dir) components are rejected
/// with a loud warning: traversal above the vault root is not allowed.
/// Absolute paths are always accepted — the user explicitly opted into an
/// external location; doctor checks their existence.
///
/// The resolved pair is validated at discovery
/// ([`Vault::validate_content_roots`]) and at the graph scan seam:
/// root-as-docs/issues and overlapping roots are rejected loudly
/// rather than silently producing malformed scan keys.
fn read_paths(nask_yaml: &Path, root: &Path) -> PathsConfig {
    let Ok(text) = fs::read_to_string(nask_yaml) else {
        return PathsConfig::default();
    };
    let Ok(mapping) = serde_yaml::from_str::<Mapping>(&text) else {
        return PathsConfig::default();
    };
    let Some(paths_block) = mapping
        .get(Value::String("paths".to_string()))
        .and_then(Value::as_mapping)
    else {
        return PathsConfig::default();
    };

    let resolve = |key: &str| -> Option<PathBuf> {
        let value = paths_block.get(Value::String(key.to_string()))?;
        let s = value.as_str()?;
        let p = PathBuf::from(s);
        if p.is_absolute() {
            return Some(p);
        }
        // Reject relative paths that contain parent-dir traversal.
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            eprintln!(
                "nask: paths.{key}: relative path {s:?} escapes the vault root \
                 (contains '..'); use an absolute path instead. Falling back \
                 to default."
            );
            return None;
        }
        Some(root.join(&p))
    };

    PathsConfig {
        docs: resolve("docs"),
        issues: resolve("issues"),
    }
}

/// The built-in default schema shipped under `resources/schemas/default.yaml`
/// (see [`crate::resources::DEFAULT_SCHEMA_YAML`]). NOT written to disk — the
/// schema is compiled into the binary and always loaded from there
/// (built-in-only, never user-written).
///
/// The bundled doc templates are declared as doc types so
/// `nask doc create --type <doc>` works out of the box; the bundled
/// issue templates stay issue-side (`issue create --template`).
///
/// The content lives in the resource file; this accessor is kept for API
/// stability.
#[must_use]
pub fn default_schema_yaml() -> String {
    crate::resources::DEFAULT_SCHEMA_YAML.to_string()
}

/// The vault-level counts the `vault info` surfaces report.
///
/// The document total is the docs-tree Markdown count plus every
/// resolvable entry declared in the `managed_paths:` register; a stale
/// register entry names no file and is a finding, never a counted
/// document. "Managed" here means declared in `managed_paths:`, not every
/// document the vault knows about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultCounts {
    /// Markdown files under the docs tree (import state ignored).
    pub docs_tree: usize,
    /// Markdown files under the issues tree.
    pub issues_tree: usize,
    /// Resolvable entries in the `managed_paths:` register.
    pub managed_entries: usize,
}

impl VaultCounts {
    /// Total documents: docs-tree Markdown plus resolvable `managed_paths:`
    /// register entries.
    #[must_use]
    pub const fn doc_count(&self) -> usize {
        self.docs_tree + self.managed_entries
    }

    /// Resolvable `managed_paths:` register entries included in
    /// [`Self::doc_count`] — the managed breakdown.
    #[must_use]
    pub const fn managed_doc_count(&self) -> usize {
        self.managed_entries
    }

    /// Markdown files under the issues tree.
    #[must_use]
    pub const fn issue_count(&self) -> usize {
        self.issues_tree
    }
}

/// Markdown issue files under the issues tree — the live issue working
/// set, the count the archive observability block reports beside the
/// archived records.
///
/// # Errors
///
/// [`crate::index::IndexError`] when the issues-tree walk fails.
pub fn markdown_issue_count(vault: &Vault) -> Result<usize, crate::index::IndexError> {
    Ok(crate::index::markdown_files(vault, &vault.issues_dir())?.len())
}

/// Count the vault's documents and issues for the `vault info` surfaces.
///
/// One projection feeds both faces: the docs-tree and issues-tree
/// Markdown walks plus the shared resolvable-register enumeration, so
/// the totals cannot drift between transports. A stale register entry is
/// excluded and stays a finding.
///
/// # Errors
///
/// [`crate::index::IndexError`] when a content-tree walk fails.
pub fn vault_counts(vault: &Vault) -> Result<VaultCounts, crate::index::IndexError> {
    Ok(VaultCounts {
        docs_tree: crate::index::markdown_files(vault, &vault.docs_dir())?.len(),
        issues_tree: markdown_issue_count(vault)?,
        managed_entries: crate::target::resolvable_register_keys(vault).len(),
    })
}

/// A portability hazard doctor reports: a case-colliding
/// stem (two managed files differing only by case) or a read-only
/// mutation target. Each maps to one doctor report line, either
/// `[COLLISION]` or `[READONLY]`.
pub struct PortabilityFinding {
    /// The report tag: `COLLISION` or `READONLY`.
    pub tag: &'static str,
    /// The managed file the finding names.
    pub path: PathBuf,
    /// The human-readable detail after the column.
    pub detail: String,
}

/// Portability preflight findings for `nask doctor`, both
/// cheap and offline:
///
/// - **Case-colliding stems** — a Linux/Unix-created vault can hold two
///   files whose full vault-relative paths differ only by case; APFS and
///   NTFS cannot hold both, so checkout on macOS/Windows breaks (git's
///   own `ls-files | sort -f | uniq -di` tripwire). A
///   collision is reported once per colliding file.
/// - **Read-only mutation targets** — a managed file with no write bits
///   fails mid-write with a confusing OS error rather than a clean
///   preflight warning. The probe uses std
///   [`std::fs::Permissions::readonly`], which reads the Unix write bits
///   and the Windows `FILE_ATTRIBUTE_READONLY` flag alike — the probe is
///   platform-neutral; the Unix leg is exercised.
///
/// Both are report-only by design — there is no safe auto-repair:
/// renaming a colliding stem would orphan its wikilinks, and clearing a
/// write bit silently changes host permissions. `doctor --fix` does not
/// act on them.
///
/// # Errors
///
/// [`crate::index::IndexError`] when a managed-file walk fails.
pub fn portability_findings(
    vault: &Vault,
) -> Result<Vec<PortabilityFinding>, crate::index::IndexError> {
    let mut findings = Vec::new();
    let mut managed = Vec::new();
    for dir in [vault.docs_dir(), vault.issues_dir()] {
        for path in crate::index::markdown_files(vault, &dir)? {
            managed.push((path, dir.clone()));
        }
    }
    // Case-collision scan: fold the full vault-relative path (case of
    // directory components included — a dir that differs only by case is
    // the same physical directory on APFS/NTFS) and group.
    let mut by_folded: std::collections::BTreeMap<String, Vec<&PathBuf>> =
        std::collections::BTreeMap::new();
    for (path, _) in &managed {
        let Some(relative) = path.strip_prefix(&vault.root).ok() else {
            continue;
        };
        let folded = relative.to_string_lossy().to_lowercase().replace('\\', "/");
        by_folded.entry(folded).or_default().push(path);
    }
    for (_, group) in by_folded {
        if group.len() < 2 {
            continue;
        }
        for path in &group {
            let others: Vec<String> = group
                .iter()
                .filter(|other| other.as_path() != path.as_path())
                .map(|other| {
                    other
                        .strip_prefix(&vault.root)
                        .map_or_else(|_| other.display().to_string(), |p| p.display().to_string())
                })
                .collect();
            findings.push(PortabilityFinding {
                tag: "COLLISION",
                path: PathBuf::from(path),
                detail: format!(
                    "stem collides case-insensitively with {} — breaks checkout on case-insensitive filesystems (APFS/NTFS); rename one to a distinct name",
                    others.join(", ")
                ),
            });
        }
    }
    // Read-only target probe: a managed file with no write bits.
    for (path, _) in &managed {
        let Ok(metadata) = fs::metadata(path) else {
            continue;
        };
        if metadata.permissions().readonly() {
            findings.push(PortabilityFinding {
                tag: "READONLY",
                path: path.clone(),
                detail: "mutation target is read-only — a write fails mid-operation with an "
                    .to_string()
                    + "OS error; restore the file's write permission (for example chmod +w) "
                    + "before editing",
            });
        }
    }
    findings.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(findings)
}
