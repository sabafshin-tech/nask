// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The nask config registry and read surface.
//!
//! One table ([`REGISTRY`]) describes every key `nask.yaml` can carry:
//! dotted key (dynamic rows carry `<...>` placeholders), value kind,
//! default, strictness, set-ability verdict, effect, and env shadow. The
//! table is the SINGLE source for `config list`/`get`, the
//! `nask://config/reference` resource, and the editor-schema coverage
//! gate — no forked per-frontend key lists.
//!
//! Host seam: the statuses/fields registry folds into this same
//! table. Statuses and fields are exactly the dynamic rows the registry
//! already carries (`status_*`, `types.<name>.*`,
//! `doc_types.<name>.*`, `issue_fields.<name>.*`), so the registry adds metadata
//! to rows / domains rather than a second registry migration.
//!
//! Read functions here are pure (no writes): [`list`], [`get`],
//! [`effective`], [`where_is`], [`check`], plus [`validate_text`] — the
//! candidate validator every loader runs against a proposed config
//! (the `set`/`unset` write pipeline and `config check` share it).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_yaml::{Mapping, Value};
use strsim::normalized_levenshtein;
use thiserror::Error;

use crate::tool_filter::{ToolAnnotation, ToolFilter, ToolGatingConfig};
use crate::vault::Vault;

/// Failures of the config read surface.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// An I/O error occurred reading the vault config.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The key is not a dotted path.
    #[error("invalid config key {key:?}: keys are dotted paths, e.g. index.auto")]
    InvalidKey {
        /// The rejected key.
        key: String,
    },
    /// The key matches no registry row; close matches are suggested.
    #[error("{}", unknown_key_message(.key, .suggestions))]
    UnknownKey {
        /// The rejected key.
        key: String,
        /// Close registry keys, best match first (empty when nothing is close).
        suggestions: Vec<String>,
    },
    /// The config file itself is malformed for a read that needs it.
    #[error("nask.yaml: {0}")]
    Config(String),
    /// A mutation precondition failed (the ONE policy seam,
    /// [`crate::mutation`]): the caller's config
    /// expect-version token was absent (`precondition_required`) or
    /// stale (`precondition_failed`), carrying the typed class, the
    /// current token, and the named recovery call. The config file path
    /// is the recovery target (read via `nask config list`).
    #[error(transparent)]
    Precondition(#[from] crate::mutation::PreconditionError),
    /// The key cannot be written through `config set`/`unset`.
    #[error("cannot {op} {key}: {reason}")]
    Refused {
        /// The attempted op.
        op: String,
        /// The key.
        key: String,
        /// Why the op is refused, with the recovery path.
        reason: String,
    },
    /// The supplied value is unusable.
    #[error("invalid value for {key}: {message}")]
    InvalidValue {
        /// The key.
        key: String,
        /// What is wrong with the value.
        message: String,
    },
    /// The edited candidate fails a loader (validate-the-result).
    #[error("the edited config would not load: {}", findings.join("; "))]
    ValidationFailed {
        /// The loader findings.
        findings: Vec<String>,
    },
    /// The lossless YAML patcher could not express the edit.
    #[error("cannot patch nask.yaml: {0}")]
    Patch(String),
}

/// The `Display` of [`ConfigError::UnknownKey`]: names the offending key
/// and the close matches (or the discovery command when none are close).
fn unknown_key_message(key: &str, suggestions: &[String]) -> String {
    if suggestions.is_empty() {
        format!("unknown config key {key:?} (run nask config list for every known key)")
    } else {
        format!(
            "unknown config key {key:?} (close matches: {})",
            suggestions.join(", ")
        )
    }
}

/// The config domain a registry row belongs to — the grouping the
/// reference page renders. The statuses/fields registry extends this
/// vocabulary (rows for statuses and fields), never replaces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigDomain {
    /// Vault identity and multi-board keys.
    Vault,
    /// Content-root overrides.
    Paths,
    /// The status machine keys.
    Workflow,
    /// Per-issue-type machine overrides.
    Types,
    /// Doc-type manifests.
    DocTypes,
    /// Additive issue fields.
    IssueFields,
    /// Built-in template filtering.
    Templates,
    /// Auto-section toggles.
    Sections,
    /// Doc-conformance severities.
    Conformance,
    /// Dependency policy.
    Deps,
    /// Embedded-block parser mode.
    Lint,
    /// Archive policy.
    Archive,
    /// Index policy.
    Index,
    /// Graph-cache policy.
    Graph,
    /// Tool gating.
    Tools,
    /// Commit-message issue linking.
    GitLinks,
}

impl ConfigDomain {
    /// The stable display label (also the reference-page grouping).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Vault => "vault",
            Self::Paths => "paths",
            Self::Workflow => "workflow",
            Self::Types => "types",
            Self::DocTypes => "doc-types",
            Self::IssueFields => "issue-fields",
            Self::Templates => "templates",
            Self::Sections => "sections",
            Self::Conformance => "conformance",
            Self::Deps => "deps",
            Self::Lint => "lint",
            Self::Archive => "archive",
            Self::Index => "index",
            Self::Graph => "graph",
            Self::Tools => "tools",
            Self::GitLinks => "git-links",
        }
    }
}

/// The value kind of a registry row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKind {
    /// A plain string scalar.
    String,
    /// A boolean scalar.
    Bool,
    /// An integer scalar.
    Int,
    /// A number scalar (float allowed).
    Number,
    /// A comma-separated status list.
    Csv,
    /// An exit-rules string (`status:target,target;...`).
    Rules,
    /// A closed enum of string values.
    Enum(&'static [&'static str]),
    /// A list of values.
    List,
    /// A mapping/structured block.
    Map,
}

impl ConfigKind {
    /// The stable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Number => "number",
            Self::Csv => "csv",
            Self::Rules => "rules",
            Self::Enum(_) => "enum",
            Self::List => "list",
            Self::Map => "map",
        }
    }

    /// The enum's allowed values, when the kind is an enum.
    #[must_use]
    pub const fn values(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Enum(values) => Some(values),
            _ => None,
        }
    }
}

/// How a loader treats unknown keys/values in the row's block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStrictness {
    /// Unknown keys/values error loudly.
    Fatal,
    /// Unknown keys/values fall back to defaults.
    Lenient,
    /// Per-value strict, per-shape lenient.
    Mixed,
}

impl ConfigStrictness {
    /// The stable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fatal => "fatal",
            Self::Lenient => "lenient",
            Self::Mixed => "mixed",
        }
    }
}

/// Whether `config set`/`unset` may write the row, and when not, why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSetAbility {
    /// A scalar settable through `config set` (validate-the-result).
    Set,
    /// A list settable through `config set --add` / `--remove`.
    SetList,
    /// File-authoring only (layout-affecting or structured).
    File,
    /// Init-owned; refused with a reason.
    ReadOnly,
    /// The key is actively rejected by the loaders.
    Rejected,
}

impl ConfigSetAbility {
    /// The stable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::SetList => "set-list",
            Self::File => "file",
            Self::ReadOnly => "read-only",
            Self::Rejected => "rejected",
        }
    }
}

/// One registry row.
#[derive(Debug, Clone, Copy)]
pub struct ConfigEntry {
    /// The dotted key; dynamic rows carry `<name>` placeholders.
    pub key: &'static str,
    /// The domain grouping.
    pub domain: ConfigDomain,
    /// The value kind.
    pub kind: ConfigKind,
    /// The default (rendered), when the key has one.
    pub default: Option<&'static str>,
    /// Loader strictness for the row's block.
    pub strictness: ConfigStrictness,
    /// The set-ability verdict.
    pub set_ability: ConfigSetAbility,
    /// One-line effect description.
    pub effect: &'static str,
    /// The env var that shadows the key, when one does.
    pub env: Option<&'static str>,
    /// Whether the key has open-ended instances (`<...>` placeholders).
    pub dynamic: bool,
}

/// A static (non-dynamic) registry row constructor.
const fn entry(
    key: &'static str,
    domain: ConfigDomain,
    kind: ConfigKind,
    default: Option<&'static str>,
    strictness: ConfigStrictness,
    set_ability: ConfigSetAbility,
    effect: &'static str,
) -> ConfigEntry {
    ConfigEntry {
        key,
        domain,
        kind,
        default,
        strictness,
        set_ability,
        effect,
        env: None,
        dynamic: false,
    }
}

/// A dynamic registry row: open-ended instances (`<...>` placeholders).
const fn dynamic(
    key: &'static str,
    domain: ConfigDomain,
    kind: ConfigKind,
    default: Option<&'static str>,
    strictness: ConfigStrictness,
    set_ability: ConfigSetAbility,
    effect: &'static str,
) -> ConfigEntry {
    ConfigEntry {
        key,
        domain,
        kind,
        default,
        strictness,
        set_ability,
        effect,
        env: None,
        dynamic: true,
    }
}

/// A row with an env shadow attached.
const fn with_env(mut row: ConfigEntry, env: &'static str) -> ConfigEntry {
    row.env = Some(env);
    row
}

// Conformance rule severities (`conformance.<rule>`, `conformance.rs`
// `ConformanceConfig::load_from_config`); all rows share the same shape.
const SEVERITY_VALUES: &[&str] = &["error", "warn", "silent"];
const CONFORMANCE_WRITES_VALUES: &[&str] = &["report", "block"];
const CLOSE_GATING_VALUES: &[&str] = &["off", "report", "block"];
const FIELD_KIND_VALUES: &[&str] = &["mandatory", "optional", "custom"];
const FIELD_TYPE_VALUES: &[&str] = &["string", "int", "bool", "list", "map"];

/// Every key `nask.yaml` can carry.
///
/// Static rows list a concrete key; dynamic rows carry `<name>`/`<type>`/
/// `<field>`/`<toggle>`/`<id>` placeholders and enumerate their concrete
/// instances from the file (see [`list`]). Dynamic rows are the host
/// seam.
#[rustfmt::skip]
pub const REGISTRY: &[ConfigEntry] = &[
    // ── vault identity ──────────────────────────────────────────────
    entry("version", ConfigDomain::Vault, ConfigKind::String, Some("\"1\""), ConfigStrictness::Lenient, ConfigSetAbility::ReadOnly, "Config-format marker; init-owned, no runtime reader"),
    entry("prefix", ConfigDomain::Vault, ConfigKind::String, Some("NASK"), ConfigStrictness::Lenient, ConfigSetAbility::ReadOnly, "Id prefix for new docs/issues; changing it splits id identity"),
    entry("author", ConfigDomain::Vault, ConfigKind::String, None, ConfigStrictness::Lenient, ConfigSetAbility::Set, "Author chain stage 2 (NASK_ACTOR -> author -> git identity)"),
    entry("projects", ConfigDomain::Vault, ConfigKind::List, None, ConfigStrictness::Lenient, ConfigSetAbility::File, "Multi-board mode: issues/<project>/<status>/, project required at create"),
    // ── content roots / the in-place register ───────────────────────
    with_env(entry("paths.docs", ConfigDomain::Paths, ConfigKind::String, Some("<root>/docs"), ConfigStrictness::Lenient, ConfigSetAbility::File, "Docs content root"), "NASK_DOCS_DIR"),
    with_env(entry("paths.issues", ConfigDomain::Paths, ConfigKind::String, Some("<root>/issues"), ConfigStrictness::Lenient, ConfigSetAbility::File, "Issues content root (archive follows)"), "NASK_ISSUES_DIR"),
    entry("managed_paths", ConfigDomain::Paths, ConfigKind::Map, None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Declared register of repository Markdown files managed in place: a vault-root-relative path key to its declared doc type"),
    // ── workflow ────────────────────────────────────────────────────
    entry("status_fsm", ConfigDomain::Workflow, ConfigKind::Bool, Some("absent = simple machine (enforced); explicit false = free-form"), ConfigStrictness::Mixed, ConfigSetAbility::Set, "Transition-enforcement switch: absent runs the simple machine; true activates the configured machine (requires status_sequence and status_exit_rules); false is free-form"),
    entry("status_custom", ConfigDomain::Workflow, ConfigKind::Csv, None, ConfigStrictness::Fatal, ConfigSetAbility::Set, "Extra statuses beyond the base set"),
    entry("status_sequence", ConfigDomain::Workflow, ConfigKind::Csv, None, ConfigStrictness::Fatal, ConfigSetAbility::Set, "Forward path for rule-less statuses"),
    entry("status_exit_rules", ConfigDomain::Workflow, ConfigKind::Rules, None, ConfigStrictness::Fatal, ConfigSetAbility::Set, "Allowed targets per status (overrides the sequence)"),
    dynamic("status_oslc_state.<status>", ConfigDomain::Workflow, ConfigKind::String, Some("the core mapping"), ConfigStrictness::Fatal, ConfigSetAbility::File, "OSLC-CM State individual each nask status refines (fixed by the core)"),
    dynamic("types.<name>.initial", ConfigDomain::Types, ConfigKind::String, Some("first of the effective sequence"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Create status for the issue type"),
    dynamic("types.<name>.sequence", ConfigDomain::Types, ConfigKind::Csv, Some("flat machine's sequence"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Per-type forward path"),
    dynamic("types.<name>.exit_rules", ConfigDomain::Types, ConfigKind::Rules, Some("flat machine's rules"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Per-type allowed targets"),
    dynamic("types.<name>.leaf", ConfigDomain::Types, ConfigKind::Bool, Some("false"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Leaf types require a parent and may not parent"),
    dynamic("types.<name>.done_when_children_done", ConfigDomain::Types, ConfigKind::Bool, Some("false"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Rollup display + doctor close suggestion (never auto-transition)"),
    // ── doc types / issue fields / templates / sections ─────────────
    dynamic("doc_types.<name>.fields.<field>.kind", ConfigDomain::DocTypes, ConfigKind::Enum(FIELD_KIND_VALUES), None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Per-type frontmatter manifest field kind"),
    dynamic("doc_types.<name>.fields.<field>.field_type", ConfigDomain::DocTypes, ConfigKind::Enum(FIELD_TYPE_VALUES), None, ConfigStrictness::Fatal, ConfigSetAbility::File, "FRONTMATTER value-type enforcement"),
    dynamic("doc_types.<name>.fields.<field>.enum_values", ConfigDomain::DocTypes, ConfigKind::List, None, ConfigStrictness::Fatal, ConfigSetAbility::File, "FRONTMATTER closed value set (implies a string field)"),
    dynamic("doc_types.<name>.sections", ConfigDomain::DocTypes, ConfigKind::List, None, ConfigStrictness::Fatal, ConfigSetAbility::File, "SECTIONS skeleton (shallow-replace per type)"),
    dynamic(
        "doc_types.<name>.dir",
        ConfigDomain::DocTypes,
        ConfigKind::String,
        None,
        ConfigStrictness::Fatal,
        ConfigSetAbility::File,
        "Declared placement directory under the docs root (overrides the built-in family for \
         the placement families; portable relative path only, no register type, and \
         `research-note` only at `research`)",
    ),
    dynamic("issue_fields.<name>.kind", ConfigDomain::IssueFields, ConfigKind::Enum(FIELD_KIND_VALUES), None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Additive issue field over the frozen core"),
    dynamic("issue_fields.<name>.field_type", ConfigDomain::IssueFields, ConfigKind::Enum(FIELD_TYPE_VALUES), None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Issue field type enforcement"),
    dynamic("issue_fields.<name>.enum_values", ConfigDomain::IssueFields, ConfigKind::List, None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Issue field closed value set (implies a string field)"),
    entry("disabled_templates", ConfigDomain::Templates, ConfigKind::List, None, ConfigStrictness::Fatal, ConfigSetAbility::SetList, "Disables built-in doc/issue templates (shadows still win)"),
    dynamic("doc_sections.default.<toggle>", ConfigDomain::Sections, ConfigKind::Bool, Some("history/comments/related on; toc/numbering off"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Auto-section and format toggles for unlisted types"),
    dynamic("doc_sections.<type>.<toggle>", ConfigDomain::Sections, ConfigKind::Bool, Some("inherits default"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Per-type override over resolved default (built-in history: false for protocol/research-brief; type must be a known doc type)"),
    // ── conformance ─────────────────────────────────────────────────
    entry("conformance.sections", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Missing required section / strict extra severity"),
    entry("conformance.frontmatter", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Field-type / out-of-set mismatch severity"),
    entry("conformance.empty_section", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Empty required section severity"),
    entry("conformance.frontmatter_duplicate", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Duplicate frontmatter key severity"),
    entry("conformance.frontmatter_style", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Ambiguous bare scalar / non-string key severity"),
    entry("conformance.relissue", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "issues/... Related link severity"),
    entry("conformance.reltarget", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Unresolvable Related target severity"),
    entry("conformance.supersede_cycle", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Supersedes cycle severity"),
    entry("conformance.supersede_orphan", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Supersedes orphan target severity"),
    entry("conformance.supersede_self", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Supersedes self-link severity"),
    entry("conformance.supersede_symmetry", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Asymmetric supersedes pair severity"),
    entry("conformance.supersede_adr", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Non-monotonic ADR chain severity"),
    entry("conformance.adr_identity", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "ADR identity: unnumbered file name, file-name/field disagreement, or duplicate number severity"),
    entry("conformance.blocked_cycle", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Dependency cycle severity"),
    entry("conformance.blocked_orphan", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Dependency orphan target severity"),
    entry("conformance.blocked_self", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Dependency self-edge severity"),
    entry("conformance.details_summary", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "<details> without <summary> severity"),
    entry("conformance.table_separator", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Over-long table delimiter severity"),
    entry("conformance.stem_ambiguity", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Ambiguous wikilink stem severity"),
    entry("conformance.slug_mismatch", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("warn"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Filename slug drift severity"),
    entry("conformance.writes", ConfigDomain::Conformance, ConfigKind::Enum(CONFORMANCE_WRITES_VALUES), Some("report"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Write-time artifact policy: report demotes findings to warnings, block rejects newly introduced markdown and conformance findings"),
    entry("conformance.missing_project", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Multi-board missing project severity"),
    entry("conformance.unknown_project", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("error"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Multi-board unknown project severity"),
    entry("conformance.link_self", ConfigDomain::Conformance, ConfigKind::Enum(SEVERITY_VALUES), Some("silent"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Self-link finding severity (opt-in)"),
    entry("conformance.strict", ConfigDomain::Conformance, ConfigKind::Bool, Some("false"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Undeclared headings become findings"),
    // ── deps ────────────────────────────────────────────────────────
    entry("deps.close_gating", ConfigDomain::Deps, ConfigKind::Enum(CLOSE_GATING_VALUES), Some("off"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Explicit-close dependency guard: block refuses while an open blocker exists, report closes with a warning naming the blockers, off (the default) keeps the unguarded behaviour"),
    // ── lint ────────────────────────────────────────────────────────
    entry("lint.blocks", ConfigDomain::Lint, ConfigKind::Enum(&["strict", "heuristic"]), Some("heuristic"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Embedded-block parser mode"),
    // ── archive ─────────────────────────────────────────────────────
    entry("archive.format", ConfigDomain::Archive, ConfigKind::Enum(&["jsonl"]), Some("jsonl"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Append-log format (only jsonl implemented)"),
    entry("archive.archive_statuses", ConfigDomain::Archive, ConfigKind::List, Some("[closed]"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Statuses that compact on write"),
    entry("archive.hydrate_statuses", ConfigDomain::Archive, ConfigKind::List, Some("every status the machine can hold"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Statuses that may materialize on edit"),
    entry("archive.compact_dirty_ratio", ConfigDomain::Archive, ConfigKind::Number, Some("unset (auto compaction off)"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Tidy-up pass trigger in (0, 1]: gates on the log's non-canonical shape (deltas and superseded snapshots), not on reclaimable bytes"),
    entry("archive.segment.max_bytes", ConfigDomain::Archive, ConfigKind::Int, Some("5242880"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Maximum bytes per closed-log file, sized so an editor and a pull-request diff still render it; a write past it seals ordered segments first, 0 disables rotation (non-zero floor 4096)"),
    // ── index / graph / gating / git links ──────────────────────────
    entry("index.auto", ConfigDomain::Index, ConfigKind::Bool, Some("true"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Auto-refresh the FTS index before searches"),
    entry("graph.stale_policy", ConfigDomain::Graph, ConfigKind::Enum(&["rebuild", "notify", "off"]), Some("rebuild"), ConfigStrictness::Fatal, ConfigSetAbility::Set, "Graph cache staleness policy"),
    entry("tools.preset", ConfigDomain::Tools, ConfigKind::Enum(&["all", "safe", "all-write"]), Some("all"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Baseline gating (safe denies destructive tools)"),
    entry("tools.deny", ConfigDomain::Tools, ConfigKind::List, None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Explicit disabled tool names (beats the preset)"),
    entry("tools.enable", ConfigDomain::Tools, ConfigKind::List, None, ConfigStrictness::Fatal, ConfigSetAbility::File, "Explicit enabled tool names (beats deny/preset)"),
    dynamic("tools.clients.<id>", ConfigDomain::Tools, ConfigKind::Map, Some("inherits the default"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Per-client preset/deny/enable block keyed by MCP client name"),
    entry("git_links.prefixes", ConfigDomain::GitLinks, ConfigKind::List, Some("[<prefix>-[a-z0-9]+]"), ConfigStrictness::Fatal, ConfigSetAbility::File, "Commit-message issue-key patterns"),
    entry("git_links.case_insensitive", ConfigDomain::GitLinks, ConfigKind::Bool, Some("true"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Case-insensitive issue-key matching"),
    entry("git_links.max_commits", ConfigDomain::GitLinks, ConfigKind::Int, Some("5000"), ConfigStrictness::Lenient, ConfigSetAbility::Set, "Commit walk bound (truncation warned)"),
    // ── rejected legacy ─────────────────────────────────────────────
    entry("id_length", ConfigDomain::Vault, ConfigKind::Int, None, ConfigStrictness::Fatal, ConfigSetAbility::Rejected, "Rejected: ids are always 6 chars; remove the key"),
];

/// The environment variables nask reads: three shadow a config key
/// (`paths.docs`, `paths.issues`, `author`) and `NASK_VAULT` pins vault
/// discovery before configuration is read.
pub const ENV_SHADOWS: [&str; 4] = [
    "NASK_VAULT",
    "NASK_DOCS_DIR",
    "NASK_ISSUES_DIR",
    "NASK_ACTOR",
];

/// Where a resolved value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigValueSource {
    /// The compiled-in default (the key is absent from the file).
    Default,
    /// The vault config file.
    File,
    /// An environment variable shadows the key.
    Env,
}

impl ConfigValueSource {
    /// The stable display label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::File => "file",
            Self::Env => "env",
        }
    }
}

/// One resolved registry row: the concrete key plus its value facts.
#[derive(Debug, Clone)]
pub struct ConfigEntryValue {
    /// The concrete dotted key (dynamic placeholders substituted).
    pub key: String,
    /// The domain label.
    pub domain: &'static str,
    /// The value-kind label.
    pub kind: &'static str,
    /// The strictness label.
    pub strictness: &'static str,
    /// The set-ability label.
    pub set_ability: &'static str,
    /// The rendered default, when the row has one.
    pub default: Option<String>,
    /// The effect description.
    pub effect: &'static str,
    /// The env var shadowing the row, when one does.
    pub env: Option<&'static str>,
    /// Whether the key is present in the config file.
    pub present: bool,
    /// Where the resolved value came from.
    pub source: ConfigValueSource,
    /// The resolved value: the env value when shadowed, else the file
    /// value; `None` when absent from both (the default applies).
    pub value: Option<String>,
    /// The raw YAML rendering of the file value (block style).
    pub raw: Option<String>,
    /// Whether the row has open-ended instances.
    pub dynamic: bool,
}

/// The `config get` view: one resolved registry row plus the config
/// file's current version token (the token a token-mandatory write takes
/// as its expectation).
#[derive(Debug, Clone)]
pub struct ConfigGet {
    /// The resolved registry row.
    pub entry: ConfigEntryValue,
    /// The current config version token (SHA-256 of the file bytes).
    pub version: String,
}

/// The `config list` view.
#[derive(Debug, Clone)]
pub struct ConfigList {
    /// The vault root.
    pub root: PathBuf,
    /// The config file path.
    pub file: PathBuf,
    /// The current config version token (SHA-256 of the file bytes).
    pub version: String,
    /// Every resolved registry row, registry order.
    pub entries: Vec<ConfigEntryValue>,
    /// Top-level file keys the registry does not know (CFG-6).
    pub unrecognized: Vec<String>,
}

/// The `config effective` view: what the tools actually enforce.
#[derive(Debug, Clone)]
pub struct EffectiveConfig {
    /// The resolved status machine.
    pub workflow: EffectiveWorkflow,
    /// The resolved archive policy.
    pub archive: EffectiveArchive,
    /// The auto-indexing toggle.
    pub index_auto: bool,
    /// The graph staleness policy.
    pub graph_stale_policy: String,
    /// The embedded-block parser mode.
    pub lint_blocks: String,
    /// The resolved gating set.
    pub tools: EffectiveTools,
    /// The effective schema's doc-type names.
    pub doc_types: Vec<String>,
    /// The declared issue-field names.
    pub issue_fields: Vec<String>,
}

/// The resolved status machine (workflow section of [`EffectiveConfig`]).
#[derive(Debug, Clone)]
pub struct EffectiveWorkflow {
    /// `simple` (no `status_*` keys), `fsm`, `free` (`status_fsm: false`),
    /// or `invalid`.
    pub mode: String,
    /// Whether transitions are enforced.
    pub fsm: bool,
    /// The transition sequence.
    pub sequence: Vec<String>,
    /// Custom statuses beyond the base set.
    pub custom: Vec<String>,
    /// Allowed targets per source status.
    pub exit_rules: Vec<(String, Vec<String>)>,
}

/// The resolved archive policy (archive section of [`EffectiveConfig`]).
#[derive(Debug, Clone)]
pub struct EffectiveArchive {
    /// The append-log format.
    pub format: String,
    /// Statuses that compact on write.
    pub archive_statuses: Vec<String>,
    /// Statuses that may materialize on edit.
    pub hydrate_statuses: Vec<String>,
    /// The dirty-ratio compaction trigger, when configured.
    pub compact_dirty_ratio: Option<f64>,
    /// The per-file byte bound of the closed logs; `0` means rotation is
    /// disabled (one unbounded log).
    pub segment_max_bytes: u64,
}

/// The resolved gating set (tools section of [`EffectiveConfig`]).
#[derive(Debug, Clone)]
pub struct EffectiveTools {
    /// The configured preset, when one is set.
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

/// The `config where` view.
#[derive(Debug, Clone)]
pub struct ConfigWhere {
    /// The vault root.
    pub root: PathBuf,
    /// The config file path.
    pub file: PathBuf,
    /// Whether the config file exists.
    pub exists: bool,
    /// Set env vars that shadow config keys, as `(name, value)`.
    pub env: Vec<(String, String)>,
    /// The current config version token (SHA-256 of the file bytes).
    pub version: String,
}

/// The `config check` view.
#[derive(Debug, Clone)]
pub struct ConfigCheck {
    /// The checked file.
    pub file: PathBuf,
    /// Every loader finding (empty = the config loads cleanly).
    pub findings: Vec<String>,
}

/// The current config version token: `sha256:<hex>` of the file bytes
/// (the same token format `read`/`edit` use — single-sourced through
/// [`crate::edit_batch::version_for`]).
#[must_use]
pub fn version_token(text: &str) -> String {
    crate::edit_batch::version_for(text)
}

/// The vault config path.
#[must_use]
pub fn config_path(vault: &Vault) -> PathBuf {
    vault.root.join(".nask").join("nask.yaml")
}

#[cfg(test)]
thread_local! {
    /// Config text reads observed on this thread, for [`config_read_count`].
    static CONFIG_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_config_read() {
    CONFIG_READS.with(|reads| reads.set(reads.get() + 1));
}

/// The number of config text reads this thread has performed — the
/// counting seam for tests that pin how often a corpus operation consults
/// `nask.yaml`.
///
/// Only the accessors in this module are counted; a caller that opens the
/// config file itself, such as the schema loader's `doc_types:` read, is
/// invisible to it. The count is thread-local, so tests that run in
/// parallel cannot see each other's reads.
#[cfg(test)]
pub(crate) fn config_read_count() -> usize {
    CONFIG_READS.with(std::cell::Cell::get)
}

/// Read the config text (missing file = empty config).
///
/// # Errors
///
/// [`ConfigError::Io`] when the file exists but cannot be read.
pub fn read_text(vault: &Vault) -> Result<String, ConfigError> {
    #[cfg(test)]
    record_config_read();
    let path = config_path(vault);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(ConfigError::Io(error)),
    }
}

/// The config text as the register readers see it: a missing or unreadable
/// file is an empty configuration. One read funnels every register
/// question that does not surface an error.
fn read_text_lossy(vault: &Vault) -> String {
    #[cfg(test)]
    record_config_read();
    fs::read_to_string(config_path(vault)).unwrap_or_default()
}

/// Parse config text into a top-level mapping (empty text = empty map).
fn parse_mapping(text: &str) -> Result<Mapping, ConfigError> {
    if text.trim().is_empty() {
        return Ok(Mapping::new());
    }
    serde_yaml::from_str::<Mapping>(text)
        .map_err(|error| ConfigError::Config(format!("invalid YAML: {error}")))
}

/// Split a dotted key into non-empty segments.
fn split_key(key: &str) -> Option<Vec<&str>> {
    let segments: Vec<&str> = key.split('.').collect();
    segments
        .iter()
        .all(|segment| !segment.is_empty())
        .then_some(segments)
}

/// Whether a pattern segment is a `<...>` placeholder.
fn is_placeholder(segment: &str) -> bool {
    segment.starts_with('<') && segment.ends_with('>') && segment.len() > 2
}

/// Whether a registry pattern matches a concrete dotted key.
fn pattern_matches(pattern: &str, segments: &[&str]) -> bool {
    let pattern: Vec<&str> = pattern.split('.').collect();
    pattern.len() == segments.len()
        && pattern
            .iter()
            .zip(segments)
            .all(|(expected, concrete)| is_placeholder(expected) || expected == concrete)
}

/// Look up a dotted path in a mapping.
pub(crate) fn value_at<'a>(mapping: &'a Mapping, segments: &[&str]) -> Option<&'a Value> {
    let (first, rest) = segments.split_first()?;
    let mut current = mapping.get(Value::String((*first).to_string()))?;
    for segment in rest {
        current = current
            .as_mapping()?
            .get(Value::String((*segment).to_string()))?;
    }
    Some(current)
}

/// The rendered value at a dotted path in a config text, when present.
pub(crate) fn value_at_rendered(text: &str, segments: &[&str]) -> Option<String> {
    let mapping = parse_mapping(text).ok()?;
    value_at(&mapping, segments).map(render_value)
}

/// Render a YAML value compactly (scalars verbatim; sequences inline).
pub(crate) fn render_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Sequence(items) => {
            let rendered: Vec<String> = items.iter().map(render_value).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Mapping(_) => "{...}".to_string(),
        Value::Tagged(tagged) => render_value(&tagged.value),
    }
}

/// Render a YAML value as block-style YAML text (trimmed).
fn render_raw(value: &Value) -> Option<String> {
    serde_yaml::to_string(value)
        .ok()
        .map(|text| text.trim_end_matches('\n').to_string())
}

/// The env var value for a row, when set and non-empty.
fn env_value(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// Build the resolved row for one concrete key path.
fn resolve(entry: &ConfigEntry, segments: &[String], mapping: &Mapping) -> ConfigEntryValue {
    let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
    let file_value = value_at(mapping, &refs);
    let shadow = entry.env.and_then(env_value);
    let source = match (&shadow, file_value) {
        (Some(_), _) => ConfigValueSource::Env,
        (None, Some(_)) => ConfigValueSource::File,
        (None, None) => ConfigValueSource::Default,
    };
    let value = match &shadow {
        Some(env) => Some(env.clone()),
        None => file_value.map(render_value),
    };
    ConfigEntryValue {
        key: segments.join("."),
        domain: entry.domain.label(),
        kind: entry.kind.label(),
        strictness: entry.strictness.label(),
        set_ability: entry.set_ability.label(),
        default: default_for(entry, segments),
        effect: entry.effect,
        env: entry.env,
        present: file_value.is_some(),
        source,
        value,
        raw: file_value.and_then(render_raw),
        dynamic: entry.dynamic,
    }
}

/// The default a row resolves to for one concrete key: the row's own
/// default, except a per-type placement row, whose default is that type's
/// built-in directory and therefore depends on the instance.
fn default_for(entry: &ConfigEntry, segments: &[String]) -> Option<String> {
    if entry.key == DOC_TYPE_DIR_KEY {
        return segments
            .get(1)
            .and_then(|doc_type| builtin_doc_type_dir(doc_type))
            .map(str::to_string);
    }
    entry.default.map(str::to_string)
}

/// Enumerate the concrete key paths of a dynamic row present in the file.
fn enumerate(entry: &ConfigEntry, mapping: &Mapping) -> Vec<Vec<String>> {
    /// Descend the non-terminal pattern segments, collecting each reached
    /// parent mapping with its concrete prefix.
    fn descend(
        pattern: &[&str],
        prefix: &[String],
        mapping: &Mapping,
        out: &mut Vec<(Vec<String>, Mapping)>,
    ) {
        match pattern.split_first() {
            None => out.push((prefix.to_vec(), mapping.clone())),
            Some((segment, rest)) => {
                if is_placeholder(segment) {
                    for (key, value) in mapping {
                        let (Some(key), Some(child)) = (key.as_str(), value.as_mapping()) else {
                            continue;
                        };
                        let mut next = prefix.to_vec();
                        next.push(key.to_string());
                        descend(rest, &next, child, out);
                    }
                } else if let Some(child) = mapping
                    .get(Value::String((*segment).to_string()))
                    .and_then(Value::as_mapping)
                {
                    let mut next = prefix.to_vec();
                    next.push((*segment).to_string());
                    descend(rest, &next, child, out);
                }
            }
        }
    }

    let pattern: Vec<&str> = entry.key.split('.').collect();
    let Some((last, parents)) = pattern.split_last() else {
        return Vec::new();
    };
    let mut reached = Vec::new();
    descend(parents, &[], mapping, &mut reached);
    let mut out = Vec::new();
    for (prefix, parent) in reached {
        if is_placeholder(last) {
            for key in parent.keys().filter_map(Value::as_str) {
                // `prefix` seeds every key of this parent, so it cannot be
                // moved into the first iteration's path (clippy's
                // suggestion does not account for the loop).
                #[allow(clippy::redundant_clone)]
                let mut concrete = prefix.clone();
                concrete.push(key.to_string());
                out.push(concrete);
            }
        } else if parent.contains_key(Value::String((*last).to_string())) {
            let mut concrete = prefix;
            concrete.push((*last).to_string());
            out.push(concrete);
        }
    }
    out
}

/// The `config list` view: every registry row resolved against the file,
/// plus the unknown top-level keys (shown as `unrecognized`, CFG-6).
///
/// # Errors
///
/// [`ConfigError::Config`] when the file does not parse as a top-level
/// mapping; [`ConfigError::Io`] on read failure.
pub fn list(vault: &Vault) -> Result<ConfigList, ConfigError> {
    let text = read_text(vault)?;
    let mapping = parse_mapping(&text)?;
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for entry in REGISTRY {
        let concrete: Vec<Vec<String>> = if entry.dynamic {
            enumerate(entry, &mapping)
        } else {
            vec![entry.key.split('.').map(str::to_string).collect()]
        };
        for segments in concrete {
            if !seen.insert(segments.join(".")) {
                continue;
            }
            entries.push(resolve(entry, &segments, &mapping));
        }
    }
    let known_top: BTreeSet<&str> = REGISTRY
        .iter()
        .filter_map(|entry| entry.key.split('.').next())
        .collect();
    let unrecognized: Vec<String> = {
        let mut keys: Vec<String> = mapping
            .keys()
            .filter_map(Value::as_str)
            .filter(|key| !known_top.contains(key))
            .map(str::to_string)
            .collect();
        // A retired key under a KNOWN block is fatally unrecognised: the
        // discovery surface must name it rather than report a healthy list
        // while the vault cannot load.
        for retired in crate::archive::retired_archive_keys(&text) {
            let key = format!("archive.{}", retired.key);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    };
    Ok(ConfigList {
        root: vault.root.clone(),
        file: config_path(vault),
        version: version_token(&text),
        entries,
        unrecognized,
    })
}

/// The registry row matching a concrete dotted key: exact static match
/// first, then the first matching dynamic pattern.
#[must_use]
pub fn find_entry(key: &str) -> Option<&'static ConfigEntry> {
    let segments: Vec<&str> = key.split('.').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    REGISTRY
        .iter()
        .find(|entry| !entry.dynamic && entry.key == key)
        .or_else(|| {
            REGISTRY
                .iter()
                .find(|entry| entry.dynamic && pattern_matches(entry.key, &segments))
        })
}

/// Close registry keys for an unknown key, best match first.
pub(crate) fn suggestions(key: &str) -> Vec<String> {
    let mut scored: Vec<(f64, &str)> = REGISTRY
        .iter()
        .map(|entry| (normalized_levenshtein(key, entry.key), entry.key))
        .filter(|(score, _)| *score >= 0.6)
        .collect();
    scored.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .partial_cmp(left_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.cmp(right))
    });
    scored
        .into_iter()
        .take(3)
        .map(|(_, entry_key)| entry_key.to_string())
        .collect()
}

/// The `config get` view: one resolved row plus the config file's
/// current version token.
///
/// # Errors
///
/// [`ConfigError::InvalidKey`] for a non-dotted key;
/// [`ConfigError::UnknownKey`] (with close matches) when no registry row
/// matches; [`ConfigError::Io`] / [`ConfigError::Config`] on read failure.
pub fn get(vault: &Vault, key: &str) -> Result<ConfigGet, ConfigError> {
    let Some(segments) = split_key(key) else {
        return Err(ConfigError::InvalidKey {
            key: key.to_string(),
        });
    };
    let Some(entry) = find_entry(key) else {
        return Err(ConfigError::UnknownKey {
            key: key.to_string(),
            suggestions: suggestions(key),
        });
    };
    let text = read_text(vault)?;
    let mapping = parse_mapping(&text)?;
    let concrete: Vec<String> = segments
        .iter()
        .map(|segment| (*segment).to_string())
        .collect();
    Ok(ConfigGet {
        entry: resolve(entry, &concrete, &mapping),
        version: version_token(&text),
    })
}

/// The `config effective` view: loader-resolved runtime state. Gating is
/// computed against the caller's known-tool annotations (the shared
/// frontend table) plus the always-enabled floor, exactly like the
/// frontends construct their filter.
///
/// # Errors
///
/// [`ConfigError::Config`] when the file cannot be parsed or a loader
/// rejects it (a vault that does not load has no effective view).
pub fn effective(
    vault: &Vault,
    annotations: &[ToolAnnotation],
    always_enabled: &[&str],
) -> Result<EffectiveConfig, ConfigError> {
    let text = read_text(vault)?;
    let mapping = parse_mapping(&text)?;
    let workflow = effective_workflow(&text, &mapping)?;
    let archive = effective_archive(vault)?;
    let index_auto = vault
        .index_auto()
        .map_err(|error| ConfigError::Config(error.to_string()))?;
    let graph_stale_policy = match vault
        .graph_stale_policy()
        .map_err(|error| ConfigError::Config(error.to_string()))?
    {
        crate::graph::StalePolicy::Rebuild => "rebuild",
        crate::graph::StalePolicy::Notify => "notify",
        crate::graph::StalePolicy::Off => "off",
    }
    .to_string();
    let lint_blocks = vault
        .lint_blocks_mode()
        .map_err(|error| ConfigError::Config(error.to_string()))?;
    let tools = effective_tools(vault, annotations, always_enabled)?;
    let schema =
        crate::doc::load_schema(vault).map_err(|error| ConfigError::Config(error.to_string()))?;
    Ok(EffectiveConfig {
        workflow,
        archive,
        index_auto,
        graph_stale_policy,
        lint_blocks: match lint_blocks {
            crate::lint_block::BlockParserMode::Strict => "strict".to_string(),
            crate::lint_block::BlockParserMode::Heuristic => "heuristic".to_string(),
        },
        tools,
        doc_types: schema.doc_types.keys().cloned().collect(),
        issue_fields: schema.issue_fields.keys().cloned().collect(),
    })
}

/// Resolve the status machine section of [`effective`].
fn effective_workflow(text: &str, mapping: &Mapping) -> Result<EffectiveWorkflow, ConfigError> {
    let status = crate::workflow::StatusMachine::load_from_config(text)
        .map_err(|error| ConfigError::Config(error.to_string()))?;
    let mode = match mapping.get(Value::String("status_fsm".to_string())) {
        None => "simple",
        Some(Value::Bool(true)) => "fsm",
        Some(Value::Bool(false)) => "free",
        Some(_) => "invalid",
    };
    Ok(EffectiveWorkflow {
        mode: mode.to_string(),
        fsm: status.fsm,
        sequence: status.sequence.iter().map(ToString::to_string).collect(),
        custom: status.custom.iter().map(ToString::to_string).collect(),
        exit_rules: status
            .exit_rules
            .iter()
            .map(|(source, targets)| {
                (
                    source.to_string(),
                    targets.iter().map(ToString::to_string).collect(),
                )
            })
            .collect(),
    })
}

/// Resolve the archive section of [`effective`].
fn effective_archive(vault: &Vault) -> Result<EffectiveArchive, ConfigError> {
    let config = vault
        .archive_config()
        .map_err(|error| ConfigError::Config(error.to_string()))?;
    let as_strings = |statuses: &[crate::issue::IssueStatus]| -> Vec<String> {
        statuses.iter().map(ToString::to_string).collect()
    };
    Ok(EffectiveArchive {
        format: config.format.to_string(),
        archive_statuses: as_strings(&config.archive_statuses),
        hydrate_statuses: as_strings(&config.hydrate_statuses),
        compact_dirty_ratio: config.compact_dirty_ratio,
        segment_max_bytes: config.segment_max_bytes,
    })
}

/// Resolve the gating section of [`effective`]: the same `ToolFilter`
/// construction both frontends use, plus the always-enabled floor.
fn effective_tools(
    vault: &Vault,
    annotations: &[ToolAnnotation],
    always_enabled: &[&str],
) -> Result<EffectiveTools, ConfigError> {
    let gating = vault
        .tool_gating_config()
        .map_err(|error| ConfigError::Config(error.to_string()))?;
    let filter = ToolFilter::new(
        ToolGatingConfig {
            preset: gating.preset,
            deny: gating.deny.clone(),
            enable: gating.enable.clone(),
            clients: gating.clients.clone(),
        },
        annotations,
    )
    .map_err(|error| ConfigError::Config(error.to_string()))?;
    let floored =
        |name: &String| always_enabled.contains(&name.as_str()) || filter.is_enabled(name, None);
    let enabled: Vec<String> = annotations
        .iter()
        .map(|annotation| annotation.name.clone())
        .filter(floored)
        .collect();
    let disabled: Vec<String> = annotations
        .iter()
        .map(|annotation| annotation.name.clone())
        .filter(|name| !floored(name))
        .collect();
    Ok(EffectiveTools {
        preset: gating.preset.map(|preset| match preset {
            crate::tool_filter::ToolPreset::All => "all".to_string(),
            crate::tool_filter::ToolPreset::Safe => "safe".to_string(),
            crate::tool_filter::ToolPreset::AllWrite => "all-write".to_string(),
        }),
        deny: gating.deny.unwrap_or_default(),
        enable: gating.enable.unwrap_or_default(),
        clients: gating.clients.unwrap_or_default().keys().cloned().collect(),
        enabled,
        disabled,
        always_enabled: always_enabled
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
    })
}

/// The `config where` view: discovery facts, the env overrides in effect
/// for this vault, and the config file's current version token.
///
/// # Errors
///
/// [`ConfigError::Io`] when the config file exists but cannot be read.
pub fn where_is(vault: &Vault) -> Result<ConfigWhere, ConfigError> {
    let file = config_path(vault);
    let env = ENV_SHADOWS
        .into_iter()
        .filter_map(|name| env_value(name).map(|value| (name.to_string(), value)))
        .collect();
    Ok(ConfigWhere {
        root: vault.root.clone(),
        exists: file.is_file(),
        file,
        env,
        version: version_token(&read_text(vault)?),
    })
}

/// The `config check` view over the current file: every loader runs
/// against the file text; findings are errors the config would raise at
/// load time.
///
/// # Errors
///
/// [`ConfigError::Io`] when the file cannot be read.
pub fn check(vault: &Vault, annotations: &[ToolAnnotation]) -> Result<ConfigCheck, ConfigError> {
    let text = read_text(vault)?;
    Ok(ConfigCheck {
        file: config_path(vault),
        findings: validate_text(vault, &text, annotations),
    })
}

/// Run every config loader against a candidate text and collect the
/// loader findings (empty = the candidate loads). This is THE
/// validate-the-result seam: the `set`/`unset` write pipeline validates
/// the patched candidate with it before any write, and `config check`
/// runs it on the current file. `root` is needed for the content-root
/// overlap checks (the same checks discovery runs).
#[must_use]
pub fn validate_text(vault: &Vault, text: &str, annotations: &[ToolAnnotation]) -> Vec<String> {
    LOADERS
        .iter()
        .flat_map(|loader| {
            (loader.check)(vault, text, annotations)
                .into_iter()
                .map(move |finding| format!("{}: {finding}", loader.name))
        })
        .collect()
}

/// Shape findings for the known config blocks: a known block key present
/// in `text` whose value is not a mapping.
///
/// The class this eliminates is the bad-indent slip — `deps:` followed by
/// an equally indented `close_gating: block` parses the block itself to
/// null, lands its keys at the top level, and a tolerant reader silently
/// falls back to the defaults. The block set is derived from the registry
/// (every dotted key's leading segment), so a new block domain arrives
/// covered: the derived walk is the pattern boundary, where a per-key
/// shape branch would have to be repeated for every domain and would rot
/// as the registry grows. A block whose dedicated loader already reports
/// its shape (`tools`, `status_oslc_state`) may report twice; the
/// duplicate finding is the price of the derivation, and loudness is the
/// invariant. Unparseable text yields no findings here (a broken document
/// is the typed loaders' finding).
#[must_use]
pub fn block_shape_findings(text: &str) -> Vec<String> {
    let Some(mapping) = candidate_mapping(text) else {
        return Vec::new();
    };
    let mut keys: Vec<&'static str> = Vec::new();
    for entry in REGISTRY {
        let Some((first, _rest)) = entry.key.split_once('.') else {
            continue;
        };
        if !keys.contains(&first) {
            keys.push(first);
        }
    }
    keys.into_iter()
        .filter_map(|key| {
            let value = mapping.get(Value::String(key.to_string()))?;
            if value.is_mapping() {
                return None;
            }
            Some(format!(
                "{key}: must be a mapping, found: {}",
                render_value(value)
            ))
        })
        .collect()
}

/// One key-placement finding: the offending dotted path and its rendered
/// message.
struct KeyPlacement {
    /// The offending key's path (`deps.close_gatting`, `close_gating`).
    path: String,
    /// Where the key sits (see [`KeyOrigin`]).
    origin: KeyOrigin,
    /// The rendered finding.
    message: String,
}

/// Where an offending key sits in the document. A single literal key at the
/// document root may itself contain dots (YAML permits it), so its path
/// cannot be told from a nested one by string shape alone — the origin is
/// what keeps a `deps.whatever` literal distinct from a real child of the
/// `deps` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyOrigin {
    /// A single literal key of the document root.
    Literal,
    /// A path assembled by descending into block subtrees.
    Nested,
}

impl KeyPlacement {
    /// Whether the placement refuses the close. The guard reads exactly one
    /// path (`deps.close_gating`), so three things refuse: a nested path
    /// under `deps`, a guard-shaped key name at any depth, and the guard path
    /// spelled as one literal top-level key. A literal that merely looks like
    /// a `deps` child (`deps.whatever`) does not — loudness and refusal stay
    /// anchored to the guard, never to "the config fails validation".
    fn refuses_the_close(&self) -> bool {
        match self.origin {
            KeyOrigin::Literal => self.path == GUARD_KEY_PATH || is_close_gating_name(&self.path),
            KeyOrigin::Nested => {
                self.path.starts_with("deps.")
                    || self
                        .path
                        .rsplit('.')
                        .next()
                        .is_some_and(is_close_gating_name)
            }
        }
    }
}

/// The registry's key tree: every registry key split into segments. A
/// `<...>` segment marks its level open-ended (the child names are user
/// data — type, field, status, client, and toggle names) and stops the
/// walk there.
#[derive(Debug, Default)]
struct KeyNamespace {
    /// The level accepts user-named children.
    open: bool,
    /// The literal child namespaces, keyed by child name.
    children: BTreeMap<&'static str, KeyNamespace>,
}

/// Build the registry's key tree (see [`KeyNamespace`]).
fn registry_key_namespace() -> KeyNamespace {
    let mut root = KeyNamespace::default();
    for entry in REGISTRY {
        let mut node = &mut root;
        for segment in entry.key.split('.') {
            if segment.starts_with('<') {
                node.open = true;
                break;
            }
            node = node.children.entry(segment).or_default();
        }
        // A mapping row's child names are the user's data — a register
        // path, a client name — so the level is open: the key walk must
        // never read one as a block child, however it is spelled.
        if entry.kind == ConfigKind::Map {
            node.open = true;
        }
    }
    root
}

/// Every block child name with the blocks that declare it (the misplaced-key
/// table).
fn child_owners(namespace: &KeyNamespace) -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut owners: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    for (block, node) in &namespace.children {
        for child in node.children.keys() {
            owners.entry(child).or_default().push(block);
        }
    }
    owners
}

/// The unknown-key finding, with the registry's close matches when any
/// exist (the `config get` suggestion surface).
fn unknown_key_finding(path: &str) -> String {
    close_match_finding(path).unwrap_or_else(|| format!("{path}: unknown key"))
}

/// The close-match rendering of a path, when the registry offers any — the
/// message-enrichment half of the in-block unknown-key finding (similarity
/// informs the message, never the decision).
fn close_match_finding(path: &str) -> Option<String> {
    let matches = suggestions(path);
    if matches.is_empty() {
        None
    } else {
        Some(format!(
            "{path}: unknown key (close matches: {})",
            matches.join(", ")
        ))
    }
}

/// The guard child name the close guard reads (the only `deps` child).
const CLOSE_GATING_KEY: &str = "close_gating";

/// The similarity floor for the guard-name rule's typo net: a name within
/// this distance of [`CLOSE_GATING_KEY`] is a close spelling of the guard key
/// and is treated as guard-shaped. Membership — the exact name, or the same
/// name after case/separator normalisation ([`normalise_guard_spelling`]) —
/// is the rule; the floor only widens it to a plausible misspelling, so a
/// typo cannot fall open.
///
/// The exception is scoped and deliberate. Similarity never decides whether a
/// key is reported — a key is reported iff it is unknown (membership) — but it
/// is retained for exactly one decision, whether the close guard refuses, and
/// only over the single closed name `close_gating`. It is sound because
/// `close_gating` is one long, distinctive compound: over the registry's key
/// segments the only name that reaches the floor is the guard key itself, so
/// the false-positive set is empty (the next-highest segment sits below 0.5).
/// A floor over many short block names cannot be sound — `debs`↔`deps` and
/// `link`↔`lint` each score 0.75, yet in each pair one name is a registry name
/// and the other is not, so similarity cannot separate a typo from a known key
/// — which is why no such floor survives: membership decides. The asymmetry is
/// deliberate: the guard gates a write, so a false negative (a silent
/// fail-open) is the expensive error and a false positive (one refusal the
/// operator resolves) is cheap.
const NEAR_MATCH_FLOOR: f64 = 0.7;

/// Normalise a key spelling for the guard-name rule: case-folded and with the
/// `-`/`_` separators removed, so `close_gating`, `CLOSE_GATING`,
/// `close-gating`, `close-GATING`, and `closegating` all reduce to the same
/// name. Membership — the guard key's exact name, or the same name after this
/// normalisation — is what decides guard-shape.
fn normalise_guard_spelling(name: &str) -> String {
    name.chars()
        .filter(|ch| !matches!(ch, '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a key name is guard-shaped: the guard key's exact name, or the
/// same name after case/separator normalisation (membership — the decider),
/// or a close spelling of the guard key within [`NEAR_MATCH_FLOOR`] (the
/// retained typo net, so a misspelling cannot fall open).
fn is_close_gating_name(name: &str) -> bool {
    let name = normalise_guard_spelling(name);
    let guard = normalise_guard_spelling(CLOSE_GATING_KEY);
    name == guard || normalized_levenshtein(&name, &guard) >= NEAR_MATCH_FLOOR
}

/// The stray-guard finding: the `close_gating` key present anywhere but the
/// one valid path (`deps.close_gating`).
fn stray_guard_key_finding(path: &str) -> String {
    format!("{path}: unknown key (the {CLOSE_GATING_KEY} guard key belongs under the deps block)")
}

/// The "belongs to" clause naming the block(s) a misplaced child's
/// declared home belongs to.
fn owner_clause(owners: &[&str]) -> String {
    let blocks = owners.join(" / ");
    let plural = if owners.len() == 1 { "" } else { "s" };
    format!("the {blocks} block{plural}")
}

/// The misplaced-child finding: a known child of a namespace-closed domain
/// at a path that is not its declared home.
fn misplaced_child_finding(path: &str, child: &str, owners: &[&str]) -> String {
    format!(
        "{path}: unknown key (the {child} key belongs under {})",
        owner_clause(owners)
    )
}

/// Collect the out-of-position children found under a top-level key the
/// registry does not know: any declared child of a namespace-closed domain
/// (the `conformace: {writes: block}` spelling that would otherwise lose its
/// decider). The decider is membership — the registry's declared child set —
/// never block-name similarity. `deps` itself is a known block, so its
/// subtree is walked by the in-block rule and never reaches here; guard-shaped
/// names are the whole-document guard scan's business ([`guard_scan_mapping`]).
///
/// The walk follows a mapping's values and a sequence's items alike, so a
/// misplaced child carried inside a sequence is found at any nesting of
/// mappings and sequences. Only this stray walk recurses sequences; the
/// in-block walk ([`collect_unknown_keys`]) stays mapping-only, because a
/// known block whose value is not a mapping is already loud through the shape
/// class ([`block_shape_findings`]).
fn collect_stray_children(
    findings: &mut Vec<KeyPlacement>,
    prefix: &str,
    mapping: &Mapping,
    owners: &BTreeMap<&'static str, Vec<&'static str>>,
) {
    for (key, value) in mapping {
        let Some(name) = key.as_str() else {
            continue;
        };
        let path = format!("{prefix}.{name}");
        if let Some(blocks) = owners.get(name) {
            findings.push(KeyPlacement {
                path: path.clone(),
                origin: KeyOrigin::Nested,
                message: misplaced_child_finding(&path, name, blocks),
            });
        }
        collect_stray_value(findings, &path, value, owners);
    }
}

/// Walk one value of the stray-child rule whatever its shape: a mapping
/// recurses into its entries, a sequence into its items, and either nesting
/// is followed to any depth. A scalar ends the walk.
fn collect_stray_value(
    findings: &mut Vec<KeyPlacement>,
    prefix: &str,
    value: &Value,
    owners: &BTreeMap<&'static str, Vec<&'static str>>,
) {
    if let Some(inner) = value.as_mapping() {
        collect_stray_children(findings, prefix, inner, owners);
    } else if let Some(items) = value.as_sequence() {
        for item in items {
            collect_stray_value(findings, prefix, item, owners);
        }
    }
}

/// The misplaced-key finding: a known block child at the top level.
fn misplaced_key_finding(key: &str, owners: &[&str]) -> String {
    format!(
        "{key}: unknown top-level key (it belongs to {})",
        owner_clause(owners)
    )
}

/// Collect the unknown keys of one block level, recursing into the child
/// namespaces the registry closes. A guard-shaped name is left to the
/// whole-document guard scan ([`guard_scan_mapping`]), so the guard's refusal
/// never rests on this walk.
fn collect_unknown_keys(
    findings: &mut Vec<KeyPlacement>,
    prefix: &str,
    mapping: &Mapping,
    node: &KeyNamespace,
) {
    if !node.open {
        for (key, _value) in mapping {
            let Some(name) = key.as_str() else {
                continue;
            };
            if node.children.contains_key(name) || is_close_gating_name(name) {
                continue;
            }
            let path = format!("{prefix}.{name}");
            findings.push(KeyPlacement {
                path: path.clone(),
                origin: KeyOrigin::Nested,
                message: unknown_key_finding(&path),
            });
        }
    }
    for (name, child) in &node.children {
        if child.children.is_empty() && !child.open {
            continue;
        }
        let Some(value) = mapping.get(Value::String((*name).to_string())) else {
            continue;
        };
        let Some(inner) = value.as_mapping() else {
            continue;
        };
        collect_unknown_keys(findings, &format!("{prefix}.{name}"), inner, child);
    }
}

/// The one valid path for the guard key: the close guard reads
/// `deps.close_gating` and nothing else, so every guard-shaped name but this
/// exact path is a finding.
const GUARD_KEY_PATH: &str = "deps.close_gating";

/// The one guard-shape scan: a guard-shaped key ([`is_close_gating_name`])
/// anywhere in the document but the one valid path (`deps.close_gating`) is a
/// finding, whatever its position or value shape. The scan descends mappings
/// and sequences alike to any depth, so a guard key inside a known block whose
/// value is not a mapping (`archive:` as a sequence, a non-mapping
/// `archive.archive_statuses`) is found by the same rule as a stray top-level
/// one — loud and refused cannot diverge by position.
///
/// It does not descend into the registry's open-ended namespaces (`types`,
/// `issue_fields`, `doc_types`, `doc_sections`, `managed_paths`,
/// `status_oslc_state`, `tools.clients.<id>`): their child names are user
/// data, so a user field, type, toggle, or registered path whose name is
/// guard-shaped stays tolerated.
fn guard_scan_mapping(
    findings: &mut Vec<KeyPlacement>,
    prefix: &str,
    mapping: &Mapping,
    node: Option<&KeyNamespace>,
) {
    if node.is_some_and(|node| node.open) {
        return;
    }
    for (key, value) in mapping {
        let Some(name) = key.as_str() else {
            continue;
        };
        let path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        };
        let origin = if prefix.is_empty() {
            KeyOrigin::Literal
        } else {
            KeyOrigin::Nested
        };
        if path != GUARD_KEY_PATH && is_close_gating_name(name) {
            findings.push(KeyPlacement {
                path: path.clone(),
                origin,
                message: stray_guard_key_finding(&path),
            });
        }
        guard_scan_value(
            findings,
            &path,
            value,
            node.and_then(|node| node.children.get(name)),
        );
    }
}

/// Walk one value of the guard scan whatever its shape: a mapping is scanned
/// by [`guard_scan_mapping`], a sequence's items are walked in place (the
/// sequence adds no path segment), and either nesting is followed to any
/// depth. A scalar ends the walk.
fn guard_scan_value(
    findings: &mut Vec<KeyPlacement>,
    prefix: &str,
    value: &Value,
    node: Option<&KeyNamespace>,
) {
    if let Some(inner) = value.as_mapping() {
        guard_scan_mapping(findings, prefix, inner, node);
    } else if let Some(items) = value.as_sequence() {
        for item in items {
            guard_scan_value(findings, prefix, item, node);
        }
    }
}

/// The registry-derived key walk behind [`block_key_findings`] and
/// [`deps_key_findings`]: the unknown-key and misplaced-child placements plus
/// the one whole-document guard-shape scan ([`guard_scan_mapping`]). A path the
/// unknown-key walk already reported is not repeated by the guard scan, so
/// each offending key yields one finding.
fn key_placements(text: &str) -> Vec<KeyPlacement> {
    let Some(mapping) = candidate_mapping(text) else {
        return Vec::new();
    };
    let namespace = registry_key_namespace();
    let mut findings = unknown_and_misplaced_placements(&mapping, &namespace);
    let seen: BTreeSet<String> = findings
        .iter()
        .map(|finding| finding.path.clone())
        .collect();
    let mut guard = Vec::new();
    guard_scan_mapping(&mut guard, "", &mapping, Some(&namespace));
    findings.extend(
        guard
            .into_iter()
            .filter(|finding| !seen.contains(finding.path.as_str())),
    );
    findings
}

/// The unknown-key and misplaced-child placements: an unknown top-level key
/// (string or not — a non-string key is unknown by construction), unknown keys
/// inside a known block (recursively, where the registry closes the child
/// namespace), a known block child misplaced to the top level, and a known
/// block child under an unknown top-level key. Guard-shaped names are the guard
/// scan's business ([`guard_scan_mapping`]), not this walk's.
fn unknown_and_misplaced_placements(
    mapping: &Mapping,
    namespace: &KeyNamespace,
) -> Vec<KeyPlacement> {
    let mut findings = Vec::new();
    // Unknown keys inside a known block, recursing where the registry
    // closes the child namespace.
    for (block, node) in &namespace.children {
        if node.children.is_empty() && !node.open {
            continue;
        }
        let Some(value) = mapping.get(Value::String((*block).to_string())) else {
            continue;
        };
        let Some(inner) = value.as_mapping() else {
            // The shape class owns non-mapping blocks.
            continue;
        };
        collect_unknown_keys(&mut findings, block, inner, node);
    }
    // A top-level key the registry does not know is loud: the decider is
    // membership in the registry's top-level names, never a similarity
    // heuristic. A known block child at the top level names its declared
    // home; a guard-shaped name is left to the whole-document guard scan,
    // whose finding names the one valid path. A non-string key is unknown by
    // construction — the registry names are strings — so it is reported with
    // its rendered value rather than skipped.
    let owners = child_owners(namespace);
    for (key, value) in mapping {
        let Some(name) = key.as_str() else {
            let rendered = render_value(key);
            findings.push(KeyPlacement {
                path: rendered.clone(),
                origin: KeyOrigin::Literal,
                message: format!("{rendered}: unknown key"),
            });
            continue;
        };
        if namespace.children.contains_key(name) {
            continue;
        }
        if let Some(blocks) = owners.get(name) {
            findings.push(KeyPlacement {
                path: name.to_string(),
                origin: KeyOrigin::Literal,
                message: misplaced_key_finding(name, blocks),
            });
        } else if !is_close_gating_name(name) {
            findings.push(KeyPlacement {
                path: name.to_string(),
                origin: KeyOrigin::Literal,
                message: unknown_key_finding(name),
            });
        }
        collect_stray_value(&mut findings, name, value, &owners);
    }
    findings
}

/// Key-placement findings: an unknown top-level key, unknown keys inside a
/// known block (recursively, where the registry closes the child namespace), a
/// known block child misplaced to the top level or under an unknown key, and a
/// guard-shaped key anywhere in the document but the one valid path
/// `deps.close_gating`.
///
/// The class this eliminates is the misnamed, misplaced, or misspelled-block
/// opt-in — `deps:` with a `close_gatting:` child, a stray top-level
/// `close_gating:`, or `dependencies:` carrying the guard child — which leaves
/// `deps.close_gating` at its default with every surface green: the value half
/// of the registry's loud posture held, the key half did not.
///
/// Similarity never decides whether a key is reported: a key is reported iff it
/// is unknown (membership — the registry's top-level names, the declared child
/// set of a namespace-closed domain, or the guard-shape scan). An unknown
/// top-level key is therefore loud — a non-string key included, rendered with
/// its value — and there is no forward-compatibility tolerance, while a `<...>`
/// placeholder marks a user-named namespace and keeps its child names tolerant.
/// Similarity is retained for exactly one decision — whether the close guard
/// refuses — and that exception is scoped to the single closed name
/// `close_gating`, whose false-positive set is empty over the registry (the
/// close-spelling matcher and its near-match floor). The walk is registry-derived
/// (a block's known children are its registry keys' next segment), so a new
/// block or key arrives covered; the guard scan covers a guard key at any
/// position and depth. Unparseable text yields no findings here.
#[must_use]
pub fn block_key_findings(text: &str) -> Vec<String> {
    key_placements(text)
        .into_iter()
        .map(|finding| finding.message)
        .collect()
}

/// The `deps`-scoped key-placement findings: an unknown key inside the
/// `deps` block, or a guard-shaped key (the exact name, a case/separator
/// variant, or a close spelling) anywhere else — the typo'd, misplaced, and
/// misspelled-block spellings of the opt-in, whatever their position or value
/// shape. The guard-shaped half comes from the one whole-document guard scan
/// (the whole-document guard scan), so a guard key is loud and refused in the same
/// places. [`Vault::close_gating`] refuses on a non-empty result: a wrong key
/// must not fall open.
///
/// The refusal is anchored to the guard's placement, not to the key walk's
/// loudness: a non-guard unknown top-level key is loud on the config surfaces
/// but does not refuse the close, even when its literal name is dotted
/// (`deps.whatever`) and so looks like a `deps` child.
#[must_use]
pub fn deps_key_findings(text: &str) -> Vec<String> {
    key_placements(text)
        .into_iter()
        .filter(KeyPlacement::refuses_the_close)
        .map(|finding| finding.message)
        .collect()
}

// ── `managed_paths:` — the declared in-place register ──────────────────
//
// The register names repository Markdown files that nask manages where
// they are: the key is the document's address (a vault-root-relative,
// `/`-separated path), and the value is its declared doc type. The load
// is split in two halves. The configuration-string half is FATAL: a vault
// whose register is malformed does not open, because the configuration is
// wrong. The filesystem-state half is a FINDING: a deleted or moved file,
// a symlinked component, a gitignored path, a case-mismatched spelling, a
// directory, or a file carrying a frontmatter block leaves a vault that
// opens and reports — a load error there would take the repair surface
// down with it. Fatal wins: when the string half reports anything, the
// filesystem half does not run, so a key that is not a `.md` path is
// never also tested for existence, symlinks or gitignore.

/// The doc type a register entry declares when the caller names none:
/// the shape-free caliber that needs no frontmatter and no sections.
pub(crate) const REGISTER_DEFAULT_TYPE: &str = "raw";

/// One declared register entry: the path key and its declared doc type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPathEntry {
    /// The register key, stored exactly as the configuration states it.
    /// A load never rewrites a key.
    pub key: String,
    /// The declared doc type for the path.
    pub declared_type: String,
}

/// The `managed_paths:` register, in declaration order.
///
/// Order is the file's own order (the config mapping preserves it), so
/// every fatal and every finding is reported in register order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedPaths {
    /// The declared entries, in register order, duplicates preserved.
    entries: Vec<ManagedPathEntry>,
}

impl ManagedPaths {
    /// The declared entries, in register order.
    #[must_use]
    pub fn entries(&self) -> &[ManagedPathEntry] {
        &self.entries
    }

    /// Whether the register declares no entry.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The number of declared entries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// The first entry declared for `key`, verbatim match.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&ManagedPathEntry> {
        self.entries.iter().find(|entry| entry.key == key)
    }

    /// The declared keys, in register order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.key.as_str())
    }
}

/// The automatic repair a register finding carries, when one exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedPathRepair {
    /// Remove the register entry; the file is never touched or recreated.
    RemoveEntry,
    /// Rewrite the register key to its on-disk spelling.
    Rekey {
        /// The full on-disk spelling of the key, all differing
        /// components substituted.
        on_disk_key: String,
    },
    /// Report-only: no automatic repair exists.
    None,
}

pub(crate) const MANAGED_ANCESTOR: &str = "MANAGED-ANCESTOR";
pub(crate) const MANAGED_CASE: &str = "MANAGED-CASE";
pub(crate) const MANAGED_DIRECTORY: &str = "MANAGED-DIRECTORY";
pub(crate) const MANAGED_FRONTMATTER: &str = "MANAGED-FRONTMATTER";
pub(crate) const MANAGED_GITIGNORED: &str = "MANAGED-GITIGNORED";
pub(crate) const MANAGED_INSPECT: &str = "MANAGED-INSPECT";
pub(crate) const MANAGED_STALE: &str = "MANAGED-STALE";
pub(crate) const MANAGED_SYMLINK: &str = "MANAGED-SYMLINK";
pub(crate) const MANAGED_UNKNOWN_TYPE: &str = "MANAGED-UNKNOWN-TYPE";

/// Every managed-path register finding rule id, sorted.
pub const MANAGED_RULE_IDS: [&str; 9] = [
    MANAGED_ANCESTOR,
    MANAGED_CASE,
    MANAGED_DIRECTORY,
    MANAGED_FRONTMATTER,
    MANAGED_GITIGNORED,
    MANAGED_INSPECT,
    MANAGED_STALE,
    MANAGED_SYMLINK,
    MANAGED_UNKNOWN_TYPE,
];

/// One register-versus-tree finding: the filesystem half of the load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPathFinding {
    /// The register key, verbatim.
    pub key: String,
    /// The type the entry declares.
    pub declared_type: String,
    /// The stable rule name (`MANAGED-STALE`, `MANAGED-SYMLINK`, ...).
    pub rule: &'static str,
    /// Whether the finding is a `warn` rather than a plain finding.
    pub warn: bool,
    /// What is wrong, and the remedy where one exists.
    pub message: String,
    /// The automatic repair the finding carries, or [`ManagedPathRepair::None`]
    /// when it is report-only.
    pub repair: ManagedPathRepair,
}

impl fmt::Display for ManagedPathFinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.key, self.message)
    }
}

/// The whole register load: the register as declared, the configuration
/// fatals, and — only when no fatal fired — the filesystem findings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedPathsCheck {
    /// The register as the configuration declares it (verbatim keys,
    /// declaration order), even when it is unsound.
    pub register: ManagedPaths,
    /// The configuration-string fatals, each naming its key, in register
    /// order. A non-empty set means the vault must not open.
    pub fatals: Vec<String>,
    /// The filesystem findings. Empty whenever [`Self::fatals`] is
    /// non-empty: fatal wins and the filesystem checks short-circuit.
    pub findings: Vec<ManagedPathFinding>,
}

impl ManagedPathsCheck {
    /// Whether the configuration half loaded (the vault may open).
    #[must_use]
    pub const fn loaded(&self) -> bool {
        self.fatals.is_empty()
    }
}

/// The raw `managed_paths` block, with duplicate keys preserved.
///
/// `serde_yaml::Mapping` refuses a duplicate key while parsing, and a
/// duplicate register key is a *config* finding that must name the key —
/// so the block is read by a visitor that keeps every pair in source
/// order instead of folding duplicates into one entry.
#[derive(Debug, Default)]
struct RawRegister {
    /// Every pair of every `managed_paths` block, source order.
    pairs: Vec<(Value, Value)>,
    /// The block's value when it is not a mapping (the malformed class).
    malformed: Option<Value>,
    /// How many `managed_paths` keys the document carries.
    blocks: usize,
}

/// One `managed_paths` value: a mapping (pairs preserved) or any other
/// shape (the malformed class).
enum RawBlock {
    /// The block as source-order pairs.
    Mapping(Vec<(Value, Value)>),
    /// A scalar or sequence block.
    Value(Value),
}

impl<'de> Deserialize<'de> for RawRegister {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ConfigVisitor;

        impl<'de> Visitor<'de> for ConfigVisitor {
            type Value = RawRegister;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("the nask.yaml mapping")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut raw = RawRegister::default();
                while let Some(key) = map.next_key::<Value>()? {
                    if key.as_str() != Some("managed_paths") {
                        map.next_value::<serde::de::IgnoredAny>()?;
                        continue;
                    }
                    raw.blocks += 1;
                    match map.next_value::<RawBlock>()? {
                        RawBlock::Mapping(pairs) => raw.pairs.extend(pairs),
                        RawBlock::Value(value) => raw.malformed = Some(value),
                    }
                }
                Ok(raw)
            }
        }

        deserializer.deserialize_map(ConfigVisitor)
    }
}

impl<'de> Deserialize<'de> for RawBlock {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BlockVisitor;

        impl<'de> Visitor<'de> for BlockVisitor {
            type Value = RawBlock;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a mapping of path to declared doc type")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut pairs = Vec::new();
                while let Some(key) = map.next_key::<Value>()? {
                    pairs.push((key, map.next_value::<Value>()?));
                }
                Ok(RawBlock::Mapping(pairs))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::Null))
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                RawBlock::deserialize(deserializer)
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::Bool(value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::Number(value.into())))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::Number(value.into())))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::Number(value.into())))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::String(value.to_string())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(RawBlock::Value(Value::String(value)))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<Value>()? {
                    items.push(item);
                }
                Ok(RawBlock::Value(Value::Sequence(items)))
            }
        }

        deserializer.deserialize_any(BlockVisitor)
    }
}

/// The document's `managed_paths` block, or `None` when the document does
/// not parse as a mapping at all (a broken document is the typed
/// loaders' finding, not the register's).
fn raw_register(text: &str) -> Option<RawRegister> {
    serde_yaml::from_str::<RawRegister>(text).ok()
}

/// The register as the configuration declares it: verbatim keys in
/// declaration order, duplicates preserved, non-string pairs and
/// non-mapping blocks dropped. An unsound register is not consumed by
/// any surface — [`managed_paths_check`] reports it as fatal instead.
#[must_use]
pub fn managed_paths_register(text: &str) -> ManagedPaths {
    let entries = raw_register(text)
        .unwrap_or_default()
        .pairs
        .into_iter()
        .filter_map(|(key, value)| {
            Some(ManagedPathEntry {
                key: key.as_str()?.to_string(),
                declared_type: value.as_str()?.to_string(),
            })
        })
        .collect();
    ManagedPaths { entries }
}

/// Whether the register key `key` is resolvable in `vault`: the file
/// exists, is a regular file, no component between it and the vault root is
/// a symlink, and the path lies outside the resolver's storage trees.
///
/// This is the register's membership rule, the one question a name
/// resolution may ask about a register key. A stale key — a file that was
/// deleted or moved — is the loader's finding to report and joins no
/// candidate set: it cannot be the answer to a name, and it must not make a
/// name ambiguous against a file nobody can open. The component walk is the
/// same one the loader's symlink finding performs, so the loader and the
/// resolver cannot disagree about which key names a file.
#[must_use]
pub fn managed_path_resolvable(vault: &Vault, key: &str) -> bool {
    managed_path_resolvable_with(vault, key, None)
}

/// [`managed_path_resolvable`] answered from the command's register
/// snapshot: the same rule, without a `nask.yaml` read. A caller that asks
/// this question for many keys — a move resolving its inbound set — passes
/// its one snapshot so the command reads the register once.
#[must_use]
pub fn managed_path_resolvable_with(
    vault: &Vault,
    key: &str,
    register: Option<&crate::target::RegisterSnapshot>,
) -> bool {
    if !is_register_key(key) {
        return false;
    }
    let declared = match register {
        Some(register) => register.declares(key),
        None => managed_paths_register(&read_text_lossy(vault))
            .get(key)
            .is_some(),
    };
    if !declared {
        return false;
    }
    key_is_resolvable(vault, key)
}

/// The filesystem half of [`managed_path_resolvable`] for a key the
/// caller already knows the register declares: the file exists, is a
/// regular file, no component between it and the vault root is a symlink,
/// and the path lies outside the resolver's storage trees.
///
/// The storage clause is [`crate::storage`]'s one root-qualified
/// predicate: a key inside a storage tree names a file `read` and `edit`
/// reject, so it joins no candidate set and no derived surface — while a
/// repository-root `templates/x.md` is ordinary path text and is served.
pub(crate) fn key_is_resolvable(vault: &Vault, key: &str) -> bool {
    if crate::storage::is_storage_path(vault, &vault.root.join(key)) {
        return false;
    }
    let components: Vec<&str> = key.split('/').collect();
    let mut current = vault.root.clone();
    for (index, component) in components.iter().enumerate() {
        let last = index + 1 == components.len();
        let exact = current.join(component);
        let Ok(metadata) = fs::symlink_metadata(&exact) else {
            return false;
        };
        if metadata.file_type().is_symlink() {
            return false;
        }
        if last {
            return metadata.is_file();
        }
        if !metadata.is_dir() {
            return false;
        }
        current = exact;
    }
    false
}

/// The declared doc type of the register entry that names `path`, when
/// the entry is resolvable. `None` for a path outside the register and
/// for a stale entry alike: a stale key names no document, so it has no
/// declared type to report.
#[must_use]
pub fn registered_declared_type(vault: &Vault, path: &Path) -> Option<String> {
    let key = crate::target::register_key(vault, path)?;
    if !managed_path_resolvable(vault, &key) {
        return None;
    }
    let text = read_text_lossy(vault);
    managed_paths_register(&text)
        .get(&key)
        .map(|entry| entry.declared_type.clone())
}

/// The per-type placement key: a relative directory under the docs root.
pub(crate) const DOC_TYPE_DIR_KEY: &str = "doc_types.<name>.dir";

/// The built-in placement table: the four subject families plus the two
/// ruled exceptions. A type absent from the table carries no placement
/// constraint, and the six register types are absent by decision.
const BUILTIN_DOC_TYPE_DIRS: &[(&str, &str)] = &[
    // Knowledge base
    ("doc", "knowledge"),
    ("decision", "knowledge"),
    ("decision-log", "knowledge"),
    ("decision-brief", "knowledge"),
    ("meeting", "knowledge"),
    ("journal", "knowledge"),
    ("glossary", "knowledge"),
    ("faq", "knowledge"),
    ("tutorial", "knowledge"),
    ("onboarding", "knowledge"),
    ("runbook", "knowledge"),
    ("readme", "knowledge"),
    ("readme-internal", "knowledge"),
    ("readme-library", "knowledge"),
    ("readme-cli", "knowledge"),
    ("readme-service", "knowledge"),
    ("readme-monorepo", "knowledge"),
    ("session-note", "knowledge"),
    // Architecture and engineering
    ("architecture", "engineering"),
    ("design-doc", "engineering"),
    ("design-doc-web-app", "engineering"),
    ("design-doc-mobile-app", "engineering"),
    ("design-doc-desktop-app", "engineering"),
    ("design-doc-universal-app", "engineering"),
    ("api-reference", "engineering"),
    ("spec-spec-kit", "engineering"),
    ("spec-openspec", "engineering"),
    ("design", "engineering"),
    ("migration-guide", "engineering"),
    // Research
    ("research-brief", "research"),
    ("experiment-report", "research"),
    ("protocol", "research"),
    // Planning
    ("plan", "planning"),
    ("plan-sprint", "planning"),
    ("plan-release", "planning"),
    ("prd", "planning"),
    ("postmortem", "planning"),
    ("postmortem-lite", "planning"),
    ("incident-report", "planning"),
    // The two ruled exceptions
    ("adr", "adr"),
    ("research-note", "research"),
];

/// The built-in family directory of `doc_type`, or `None` when the type
/// carries no built-in placement.
fn builtin_doc_type_dir(doc_type: &str) -> Option<&'static str> {
    BUILTIN_DOC_TYPE_DIRS
        .iter()
        .find(|(name, _)| *name == doc_type)
        .map(|(_, directory)| *directory)
}

/// The six register types: their paths are read by the program that
/// consumes them (GitHub, an agent), so they carry no placement and a
/// declared `dir` for one is refused at check and use.
const REGISTER_DOC_TYPES: &[&str] = &[
    "changelog",
    "contributing-guide",
    "code-of-conduct",
    "security-policy",
    "vulnerability-advisory",
    "agents",
];

/// One consumer-fixed legal location of a register type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterLocation {
    /// A fixed vault-root-relative path.
    Fixed(&'static str),
    /// A file directly under the vault's configured docs root.
    DocsRoot(&'static str),
}

/// The legal locations each register type is read from: the single table
/// lint and doctor consume. Order is the consumer's precedence — `.github/`,
/// then the repository root, then the docs root. A type with an empty list
/// has no consumer-imposed location.
const REGISTER_DOC_TYPE_LOCATIONS: &[(&str, &[RegisterLocation])] = &[
    ("changelog", &[RegisterLocation::Fixed("CHANGELOG.md")]),
    (
        "contributing-guide",
        &[
            RegisterLocation::Fixed(".github/CONTRIBUTING.md"),
            RegisterLocation::Fixed("CONTRIBUTING.md"),
            RegisterLocation::DocsRoot("CONTRIBUTING.md"),
        ],
    ),
    (
        "code-of-conduct",
        &[
            RegisterLocation::Fixed(".github/CODE_OF_CONDUCT.md"),
            RegisterLocation::Fixed("CODE_OF_CONDUCT.md"),
            RegisterLocation::DocsRoot("CODE_OF_CONDUCT.md"),
        ],
    ),
    (
        "security-policy",
        &[
            RegisterLocation::Fixed(".github/SECURITY.md"),
            RegisterLocation::Fixed("SECURITY.md"),
            RegisterLocation::DocsRoot("SECURITY.md"),
        ],
    ),
    ("vulnerability-advisory", &[]),
    ("agents", &[RegisterLocation::Fixed("AGENTS.md")]),
];

/// Whether `name` is one of the register doc types: its path is read by the
/// tool that consumes the file, so nask fixes its allowed locations and
/// never moves it.
#[must_use]
pub(crate) fn is_register_doc_type(name: &str) -> bool {
    REGISTER_DOC_TYPES.contains(&name)
}

/// The vault-root-relative, `/`-separated locations a document of
/// `doc_type` is read from, in the consumer's precedence order; `None` when
/// `doc_type` is not a register type, and an empty list for a type with no
/// consumer-imposed location.
///
/// The docs-root member resolves against the vault's configured docs root,
/// so a customised layout keeps its legal set in the configured spelling.
#[must_use]
pub(crate) fn register_doc_type_legal_locations(
    vault: &Vault,
    doc_type: &str,
) -> Option<Vec<String>> {
    let (_, locations) = REGISTER_DOC_TYPE_LOCATIONS
        .iter()
        .find(|(name, _)| *name == doc_type)?;
    let docs_root = crate::graph::vault_relative_path(vault, &vault.docs_dir());
    Some(
        locations
            .iter()
            .map(|location| match location {
                RegisterLocation::Fixed(path) => (*path).to_string(),
                RegisterLocation::DocsRoot(suffix) => format!("{docs_root}/{suffix}"),
            })
            .collect(),
    )
}

/// The legal locations of a register type as a user reads them: each
/// backticked, comma-separated with `or` before the last; a single fixed
/// location is named as the repository-root location.
#[must_use]
pub(crate) fn register_legal_locations_phrase(legal: &[String]) -> String {
    match legal {
        [] => String::new(),
        [single] => format!("{single} at the repository root"),
        [head @ .., last] => {
            let listed = head.join(", ");
            format!("{listed} or {last}")
        }
    }
}

/// Whether a declared placement directory is a portable relative
/// directory under the docs root: non-empty, trimmed, no whitespace
/// (Unicode, so U+0085 included), no backslash, no control character, no
/// U+FEFF, no colon, no Windows-reserved character (`<` `>` `"` `|` `?`
/// `*`), no absolute or drive-prefixed form, and every `/`-separated
/// segment a plain name (no empty, no `.`, no `..`, no leading dot, no
/// trailing dot, no Windows-reserved device name).
///
/// The verdict is platform-independent by decision: a vault config is
/// committed and shared, so a value must mean the same thing on every
/// machine that clones it.
#[must_use]
pub fn is_portable_placement_dir(value: &str) -> bool {
    if value.is_empty()
        || value != value.trim()
        || value.chars().any(char::is_whitespace)
        || value
            .chars()
            .any(|character| character.is_control() || character == '\u{FEFF}')
        || value.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || value.starts_with('/')
        || Path::new(value).is_absolute()
    {
        return false;
    }
    value.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && !segment.starts_with('.')
            && !segment.ends_with('.')
            && !is_reserved_device_name(segment)
    })
}

/// The Windows reserved device names, one const set: the schema's
/// device-name class is the documented superset, so the editor accepts a
/// name this predicate refuses.
const RESERVED_DEVICE_NAMES: &[&str] = &[
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "COM\u{00B9}",
    "COM\u{00B2}",
    "COM\u{00B3}",
    "LPT\u{00B9}",
    "LPT\u{00B2}",
    "LPT\u{00B3}",
    "CONIN$",
    "CONOUT$",
    "CLOCK$",
];

/// Whether one path segment is a Windows reserved device name, compared
/// case-insensitively on the base up to the first dot: `NUL`, `nul.txt`
/// and `COM1.md` are all reserved.
fn is_reserved_device_name(segment: &str) -> bool {
    let base = segment.split('.').next().unwrap_or(segment);
    let upper = base.to_ascii_uppercase();
    RESERVED_DEVICE_NAMES.contains(&upper.as_str())
}

/// The refusal one `doc_types.<name>.dir` declaration earns, in user
/// terms: a register type carries none, a research-note may not leave
/// `research` until the category field is retired, and a value must pass
/// the portable directory rule.
fn declaration_refusal(name: &str, value: &str) -> Option<String> {
    if is_register_doc_type(name) {
        return Some(format!(
            "doc_types.{name}.dir must not be declared: {name} is a register type whose \
             location is fixed by the tool that reads it — remove the key and create the file \
             where that tool looks"
        ));
    }
    if name == "research-note" && value != "research" {
        return Some(format!(
            "doc_types.{name}.dir must be research: a research-note's category is the \
             subdirectory of docs/research/ it sits in, so no other base can hold one — \
             remove the key or set it to research"
        ));
    }
    if !is_portable_placement_dir(value) {
        return Some(format!(
            "doc_types.{name}.dir {value} is not a portable relative directory under the \
             docs root: use one or more /-separated names with no absolute or drive form, \
             no ./../leading-dot segment, no colon, no Windows-reserved character, no \
             control character, no whitespace, no trailing dot and no reserved device name"
        ));
    }
    None
}

/// The doc type names a candidate config may address: the base schema's
/// types with the candidate's own `doc_types:` manifests applied (a
/// placement-only `.dir` entry registers no type; the tracker-owned
/// `issue` type is never a doc type). `None` when the schema side does
/// not parse — the name check is suppressed so the schema loader reports
/// that error instead of a duplicate finding.
fn candidate_doc_type_names(
    mut schema: crate::schema::DocSchema,
    text: &str,
) -> Option<BTreeSet<String>> {
    let config =
        crate::schema::SchemaConfig::load_from_config(&without_doc_type_dirs(text)).ok()?;
    crate::schema::apply_doc_type_overrides(&mut schema, &config).ok()?;
    schema.doc_types.remove("issue");
    Some(schema.doc_types.into_keys().collect())
}

/// The base schema a vault resolves doc types against: a legacy
/// `.nask/schema.yaml` when present, else the built-in default schema.
/// `None` when the legacy file cannot be read or parsed.
fn base_doc_schema(vault: &Vault) -> Option<crate::schema::DocSchema> {
    let path = vault.schema_path();
    if path.exists() {
        let text = fs::read_to_string(&path).ok()?;
        return crate::schema::parse_schema(&text).ok();
    }
    Some(crate::schema::builtin_schema())
}

/// The doc type names a standalone nask.yaml text may address in
/// `doc_sections:`: the built-in schema's types plus any types its own
/// `doc_types:` manifests declare.
pub(crate) fn standalone_doc_type_names(text: &str) -> Option<BTreeSet<String>> {
    candidate_doc_type_names(crate::schema::builtin_schema(), text)
}

/// The doc type names a vault's config may address in `doc_sections:`:
/// the vault's base schema types (legacy schema when present, else
/// built-in) plus any types the candidate text's own `doc_types:`
/// manifests declare.
pub(crate) fn vault_doc_type_names(vault: &Vault, text: &str) -> Option<BTreeSet<String>> {
    candidate_doc_type_names(base_doc_schema(vault)?, text)
}

/// The names a placement declaration may address: every built-in type plus
/// every type the candidate config's own manifest declares; `None` when the
/// manifest does not parse (the name check is suppressed, matching the
/// loader, which leaves that error to the manifest loader).
fn placement_known_names(text: &str) -> Option<BTreeSet<String>> {
    candidate_doc_type_names(crate::schema::builtin_schema(), text)
}

/// The per-type placement table one operation resolves from: the declared
/// `doc_types.<name>.dir` values are read once when the table is built, so
/// a lint, validate, create or import run answers every type without
/// touching the config again. Building a fresh table per operation keeps a
/// written config from being read stale.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacementTable {
    docs_root: PathBuf,
    declared: std::collections::BTreeMap<String, Option<String>>,
}

impl PlacementTable {
    /// Read the vault config once and collect every declared placement
    /// directory, safe or not: [`Self::dir`] filters an unhonourable one
    /// and [`Self::refusal`] reports it.
    ///
    /// The table applies the loader's name rule too: a `dir` whose name no
    /// built-in type and no declared manifest entry names is dropped, so
    /// the read path never resolves a placement for a type that does not
    /// exist. When the manifest itself does not parse, the name check is
    /// suppressed — the manifest loader already reports that error.
    #[must_use]
    pub fn load(vault: &Vault) -> Self {
        Self::from_text(vault.docs_dir(), &read_text_lossy(vault))
    }

    /// The table for one vault, parsed from config text the caller has
    /// already read — so a command that reads the config for the register
    /// reads it once for both.
    #[must_use]
    pub fn from_text(docs_root: PathBuf, text: &str) -> Self {
        let known_names = placement_known_names(text);
        let declared = parse_mapping(text)
            .ok()
            .and_then(|mapping| mapping.get(Value::String("doc_types".to_string())).cloned())
            .and_then(|value| value.as_mapping().cloned())
            .map_or_else(std::collections::BTreeMap::new, |block| {
                block
                    .iter()
                    .filter_map(|(name, value)| {
                        let name = name.as_str()?;
                        let directory =
                            value.as_mapping()?.get(Value::String("dir".to_string()))?;
                        if let Some(known) = &known_names
                            && !known.contains(name)
                        {
                            return None;
                        }
                        Some((name.to_string(), directory.as_str().map(str::to_string)))
                    })
                    .collect::<std::collections::BTreeMap<String, Option<String>>>()
            });
        Self {
            docs_root,
            declared,
        }
    }

    /// The directory a document of `doc_type` belongs under, as an
    /// absolute path beneath the vault's docs root; `None` when the type
    /// carries no placement. Only an honourable declaration overrides the
    /// built-in family; a refused one is left for [`Self::refusal`].
    #[must_use]
    pub fn dir(&self, doc_type: &str) -> Option<PathBuf> {
        let declared = self
            .declared
            .get(doc_type)
            .and_then(Option::as_deref)
            .filter(|value| declaration_refusal(doc_type, value).is_none());
        let directory = declared.or_else(|| builtin_doc_type_dir(doc_type))?;
        Some(self.docs_root.join(directory))
    }

    /// Why the type's declared directory cannot be honoured, in user
    /// terms; `None` when it is absent or honourable. A write that
    /// resolves placement refuses with this message.
    #[must_use]
    pub fn refusal(&self, doc_type: &str) -> Option<String> {
        match self.declared.get(doc_type) {
            None => None,
            Some(Some(value)) => declaration_refusal(doc_type, value),
            Some(None) => Some(format!(
                "doc_types.{doc_type}.dir must be a relative directory under the docs root"
            )),
        }
    }
}

/// `text` with every `doc_types.<name>.dir` key removed: the placement key
/// rides the config registry and the resolver, while the manifest parser
/// (`DocType`, `deny_unknown_fields` with `fields` and `sections`) reads
/// the same block.
pub(crate) fn without_doc_type_dirs(text: &str) -> String {
    let Ok(mapping) = parse_mapping(text) else {
        return text.to_string();
    };
    let Some(types) = mapping
        .get(Value::String("doc_types".to_string()))
        .and_then(Value::as_mapping)
    else {
        return text.to_string();
    };
    let mut stripped = mapping.clone();
    let mut clean = Mapping::new();
    for (name, value) in types {
        // A non-mapping entry is the manifest parser's finding, not this
        // key's: keep it so the shape error still fires.
        let Some(entry) = value.as_mapping() else {
            clean.insert(name.clone(), value.clone());
            continue;
        };
        let mut entry = entry.clone();
        entry.remove(Value::String("dir".to_string()));
        // A placement-only declaration is not a manifest override.
        if entry.is_empty() {
            continue;
        }
        clean.insert(name.clone(), Value::Mapping(entry));
    }
    stripped.insert(
        Value::String("doc_types".to_string()),
        Value::Mapping(clean),
    );
    serde_yaml::to_string(&stripped).unwrap_or_else(|_| text.to_string())
}

/// The directory a document of `doc_type` belongs under, as an absolute
/// path beneath the vault's docs root; `None` when the type carries no
/// placement. A declared `doc_types.<name>.dir` overrides the built-in
/// family; an unsafe declared value is refused by the config checker and
/// the built-in directory applies. This one-shot form reads the config;
/// a caller resolving many types builds [`PlacementTable`] once instead.
#[must_use]
pub fn doc_type_dir(vault: &Vault, doc_type: &str) -> Option<PathBuf> {
    PlacementTable::load(vault).dir(doc_type)
}

/// Whether `key` is a vault-root-relative, `/`-separated `.md` path with
/// no `./` prefix, no `..` component and no absolute form (no leading
/// `/`, no drive prefix, no backslash separators).
#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "the key rule names `.md` exactly: `README.MD` is refused, so a \
              case-insensitive extension match would admit a key the shape rule rejects"
)]
pub(crate) fn is_register_key(key: &str) -> bool {
    let drive_prefix = key.split('/').next().is_some_and(|first| {
        first.len() == 2 && first.ends_with(':') && first.as_bytes()[0].is_ascii_alphabetic()
    });
    !key.is_empty()
        && !key.contains('\0')
        && !key.contains('\\')
        && !key.starts_with('/')
        && !Path::new(key).is_absolute()
        && !drive_prefix
        && key.ends_with(".md")
        && key
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
}

/// The declared doc type names for `vault`, when the effective schema
/// loads.
///
/// A schema that cannot load is reported by its own loader, and the
/// unknown-type finding is suppressed rather than guessing from a
/// fallback manifest: a malformed schema must not produce a false
/// "unknown type" row against an otherwise sound register.
fn declared_doc_types(vault: &Vault) -> Option<BTreeSet<String>> {
    crate::doc::load_schema(vault)
        .ok()
        .map(|schema| schema.doc_types.into_keys().collect())
}

/// The configuration-string fatals, each naming its key, in register
/// order, first failing class per key.
///
/// The classes run in a stated order — key shape, duplicate key,
/// case-only pair, content-root overlap, value shape — and every fatal
/// is collected: no fatal is suppressed in favour of another. A
/// non-empty string naming no declared doc type is not fatal: the vault
/// opens, the file keeps rendering, and the loader reports the unknown
/// type as a finding.
pub(crate) fn managed_paths_fatals(vault: &Vault, text: &str) -> Vec<String> {
    let Some(raw) = raw_register(text) else {
        return Vec::new();
    };
    if raw.blocks == 0 {
        return Vec::new();
    }
    if raw.blocks > 1 {
        return vec!["the block is declared more than once".to_string()];
    }
    if let Some(value) = raw.malformed {
        return vec![format!(
            "expected a mapping of vault-root-relative Markdown paths to a declared doc \
             type, found: {} (an empty register is {{}} or an absent key)",
            render_value(&value)
        )];
    }
    let mut shaped: Vec<&str> = Vec::new();
    let mut fatals = Vec::new();
    for (key, value) in &raw.pairs {
        let Some(key) = key.as_str() else {
            fatals.push(format!(
                "key {} is not a vault-root-relative, /-separated .md path (a key must be a \
                 string)",
                render_value(key)
            ));
            continue;
        };
        if !is_register_key(key) {
            fatals.push(format!(
                "key {key} is not a vault-root-relative, /-separated .md path (no ./ \
                 prefix, no .., no absolute form)"
            ));
            continue;
        }
        if shaped.contains(&key) {
            fatals.push(format!(
                "key {key} is declared more than once (a duplicate key is a config error, not \
                 last-wins)"
            ));
            continue;
        }
        if let Some(other) = shaped
            .iter()
            .find(|other| other.eq_ignore_ascii_case(key) && **other != key)
        {
            fatals.push(format!(
                "keys {other} and {key} differ only by ASCII case (the register is committed \
                 and a clone must resolve the same files on every machine)"
            ));
            continue;
        }
        shaped.push(key);
        if let Some((label, root)) = content_root_hit(vault, &vault.root.join(key)) {
            fatals.push(format!(
                "key {key} sits inside the {label} content root ({}): one file must not have \
                 two identities",
                crate::graph::vault_relative_path(vault, &root)
            ));
            continue;
        }
        match value.as_str() {
            None => fatals.push(format!(
                "key {key} must name one declared doc type, found: {}",
                render_value(value)
            )),
            Some(declared_type) if declared_type.trim().is_empty() => fatals.push(format!(
                "key {key} must name one declared doc type, found: {}",
                render_value(value)
            )),
            Some(_) => {}
        }
    }
    fatals
}

/// The content root `path` sits inside, with the root's label.
fn content_root_hit(vault: &Vault, path: &Path) -> Option<(&'static str, PathBuf)> {
    let resolved = crate::vault::comparison_form(path);
    [("docs", vault.docs_dir()), ("issues", vault.issues_dir())]
        .into_iter()
        .find(|(_, root)| resolved.starts_with(crate::vault::comparison_form(root)))
}

/// The configuration-string fatals with the block's name prefixed — the
/// rendering discovery and `config check` both report. (`validate_text`
/// prefixes its own findings, so the loader takes the unprefixed set.)
pub(crate) fn managed_paths_fatal_lines(vault: &Vault, text: &str) -> Vec<String> {
    managed_paths_fatals(vault, text)
        .into_iter()
        .map(|fatal| format!("managed_paths: {fatal}"))
        .collect()
}

/// The whole register load (see [`ManagedPathsCheck`]).
#[must_use]
pub fn managed_paths_check(vault: &Vault, text: &str) -> ManagedPathsCheck {
    let register = managed_paths_register(text);
    let fatals = managed_paths_fatal_lines(vault, text);
    if !fatals.is_empty() {
        return ManagedPathsCheck {
            register,
            fatals,
            findings: Vec::new(),
        };
    }
    let declared = declared_doc_types(vault);
    let findings = register
        .entries
        .iter()
        .flat_map(|entry| entry_findings(vault, entry, declared.as_ref()))
        .collect();
    ManagedPathsCheck {
        register,
        fatals,
        findings,
    }
}

/// The register findings for the vault's current configuration.
///
/// This is the finding seam every surface reads (`validate`, `lint`,
/// `doctor`); a vault whose register is fatal opens no surface at all, so
/// the fatal half is reported by discovery and `config check` instead.
#[must_use]
pub fn managed_path_findings(vault: &Vault) -> Vec<ManagedPathFinding> {
    let text = fs::read_to_string(config_path(vault)).unwrap_or_default();
    managed_paths_check(vault, &text).findings
}

/// The filesystem-state findings for one declared entry.
#[expect(
    clippy::too_many_lines,
    reason = "the register-versus-tree walk is one flat pass over the key's components"
)]
fn entry_findings(
    vault: &Vault,
    entry: &ManagedPathEntry,
    declared_types: Option<&BTreeSet<String>>,
) -> Vec<ManagedPathFinding> {
    let mut findings = Vec::new();
    let components: Vec<&str> = entry.key.split('/').collect();
    let mut current = vault.root.clone();
    let mut relative = String::new();
    let mut on_disk_components: Vec<String> = Vec::new();
    let mut case_diff = false;
    let mut variant_only = false;
    for (index, component) in components.iter().enumerate() {
        let last = index + 1 == components.len();
        if !relative.is_empty() {
            relative.push('/');
        }
        relative.push_str(component);
        let exact = current.join(component);
        // Resolve the component: the exact spelling, or — when the exact
        // spelling is absent — the case variant the directory lists.
        let (used, candidate, metadata, is_variant) = match fs::symlink_metadata(&exact) {
            Ok(metadata) => {
                if let Some(actual) = case_spelling(&current, component) {
                    case_diff = true;
                    let candidate = current.join(&actual);
                    (actual, candidate, metadata, false)
                } else {
                    ((*component).to_string(), exact, metadata, false)
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(actual) = case_spelling(&current, component) else {
                    findings.push(entry.stale_finding());
                    return findings;
                };
                let candidate = current.join(&actual);
                let metadata = match fs::symlink_metadata(&candidate) {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        findings.push(entry.finding(
                            MANAGED_INSPECT,
                            false,
                            format!("cannot inspect the registered path: {error}"),
                        ));
                        return findings;
                    }
                };
                case_diff = true;
                variant_only = true;
                (actual, candidate, metadata, true)
            }
            Err(error) => {
                findings.push(entry.finding(
                    MANAGED_INSPECT,
                    false,
                    format!("cannot inspect the registered path: {error}"),
                ));
                return findings;
            }
        };
        if metadata.file_type().is_symlink() {
            let resolved = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
            findings.push(entry.finding(
                MANAGED_SYMLINK,
                false,
                format!(
                    "the path has a symlinked component {relative} (resolving to {}); \
                     a registered file and every directory between it and the vault root \
                     must be real, or one file would hold two keys through a linked parent",
                    crate::graph::vault_relative_path(vault, &resolved)
                ),
            ));
            return findings;
        }
        if last && metadata.is_dir() {
            let message = if is_variant {
                format!(
                    "the key's last component is a directory on disk ({used}), not a \
                     Markdown file"
                )
            } else {
                "the key's last component is a directory, not a Markdown file".to_string()
            };
            findings.push(entry.finding(MANAGED_DIRECTORY, false, message));
            return findings;
        }
        if !last && !metadata.is_dir() {
            findings.push(entry.finding(
                MANAGED_ANCESTOR,
                false,
                format!("the key's ancestor {relative} is not a directory"),
            ));
            return findings;
        }
        if is_variant && last && !metadata.is_file() {
            findings.push(entry.finding(
                MANAGED_INSPECT,
                false,
                format!("the case-variant last component {used} is not a regular Markdown file"),
            ));
            return findings;
        }
        on_disk_components.push(used);
        current = candidate;
    }
    if case_diff {
        let on_disk_key = on_disk_components.join("/");
        findings.push(entry.case_finding(&on_disk_key, variant_only));
        if variant_only {
            return findings;
        }
    }
    if frontmatter_at_byte_zero(&current) {
        findings.push(
            entry.finding(
                MANAGED_FRONTMATTER,
                false,
                "registered document carries a frontmatter block at byte 0: that is a second \
             identity — remove the block and register the file in place, or keep the document in \
             the docs tree"
                    .to_string(),
            ),
        );
    }
    if let Some(reason) = gitignored_reason(vault, &entry.key) {
        findings.push(entry.finding_with(
            MANAGED_GITIGNORED,
            true,
            format!(
                "the path is gitignored ({reason}); the register is committed and the file is \
                 not — track the file or remove the entry"
            ),
            ManagedPathRepair::RemoveEntry,
        ));
    }
    if let Some(declared_types) = declared_types
        && !declared_types.contains(&entry.declared_type)
    {
        findings.push(entry.finding(
            MANAGED_UNKNOWN_TYPE,
            false,
            format!(
                "declares type {}, which is not a declared doc type: the file keeps rendering, \
                 and validation reports the unknown type — re-import the path with --type \
                 <type> naming an existing type, or remove the entry",
                entry.declared_type
            ),
        ));
    }
    findings
}

impl ManagedPathEntry {
    /// The stale-entry finding: the declared path is missing, with the
    /// restore-or-remove guidance and the moved-file remedy.
    fn stale_finding(&self) -> ManagedPathFinding {
        self.finding_with(
            MANAGED_STALE,
            false,
            format!(
                "registered document is missing (declared type {0}); restore the file at this \
                 path or remove the entry — if the file was moved, run nask doc import \
                 <new-path> --type {0} at its new path",
                self.declared_type
            ),
            ManagedPathRepair::RemoveEntry,
        )
    }

    /// One report-only finding for this entry.
    fn finding(&self, rule: &'static str, warn: bool, message: String) -> ManagedPathFinding {
        self.finding_with(rule, warn, message, ManagedPathRepair::None)
    }

    /// One finding for this entry carrying its automatic repair.
    fn finding_with(
        &self,
        rule: &'static str,
        warn: bool,
        message: String,
        repair: ManagedPathRepair,
    ) -> ManagedPathFinding {
        ManagedPathFinding {
            key: self.key.clone(),
            declared_type: self.declared_type.clone(),
            rule,
            warn,
            message,
            repair,
        }
    }

    /// The case-mismatch finding. `stale` records the case-sensitive
    /// state (the key's exact path does not exist and only a case variant
    /// does); the other state is the case-insensitive one, where the key
    /// and the on-disk spelling name one file.
    fn case_finding(&self, on_disk_key: &str, stale: bool) -> ManagedPathFinding {
        let (message, repair) = if stale {
            (
                format!(
                    "the on-disk spelling {on_disk_key} differs only by ASCII case from the \
                     key (declared type {}); the two names are different files here, so the \
                     entry is stale — the key is not rewritten, and the variant is offered",
                    self.declared_type
                ),
                ManagedPathRepair::None,
            )
        } else if is_register_key(on_disk_key) {
            (
                format!(
                    "the on-disk spelling {on_disk_key} differs only by ASCII case from the \
                     key (declared type {}); the names are one file here, so the spelling is \
                     repairable and doctor fix rewrites the key",
                    self.declared_type
                ),
                ManagedPathRepair::Rekey {
                    on_disk_key: on_disk_key.to_string(),
                },
            )
        } else {
            (
                format!(
                    "the on-disk spelling {on_disk_key} differs only by ASCII case from the \
                     key (declared type {}); the names are one file here, but the on-disk \
                     spelling is not a valid register key (a register key must end in .md), \
                     so the key is not rewritten and the spelling is reported only",
                    self.declared_type
                ),
                ManagedPathRepair::None,
            )
        };
        self.finding_with(MANAGED_CASE, true, message, repair)
    }
}

/// The directory entry that differs from `component` only by ASCII case,
/// when no byte-identical entry exists.
fn case_spelling(dir: &Path, component: &str) -> Option<String> {
    let names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect();
    if names.iter().any(|name| name == component) {
        return None;
    }
    let mut variants: Vec<String> = names
        .into_iter()
        .filter(|name| name.eq_ignore_ascii_case(component))
        .collect();
    variants.sort();
    variants.into_iter().next()
}

/// Whether the file's own frontmatter block opens at byte 0. A fenced
/// example containing `---` is body content, so the question is asked of
/// the document shape, not of the presence of a fence.
fn frontmatter_at_byte_zero(path: &Path) -> bool {
    fs::read_to_string(path)
        .is_ok_and(|text| matches!(crate::parse::split_frontmatter_raw(&text), Ok((Some(_), _))))
}

/// The ignore rule that hides `key`, when git reports one.
fn gitignored_reason(vault: &Vault, key: &str) -> Option<String> {
    crate::hygiene::git_ignore_source(&vault.root, key).or_else(|| {
        (crate::hygiene::git_ignored(&vault.root, key) == Some(true))
            .then(|| "an ignore rule".to_string())
    })
}

/// The `managed_paths:` check: the configuration fatals (the vault fails
/// to open on any of them) and nothing else — the filesystem half is a
/// finding, never a load error.
fn loader_managed_paths(vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    managed_paths_fatals(vault, text)
}

/// One loader the candidate validator runs: a stable name (the finding
/// prefix and the test-coverage key) plus its check.
struct ConfigLoader {
    /// The stable loader name (also the finding prefix).
    name: &'static str,
    /// Run the loader against a candidate text, returning its findings.
    check: fn(&Vault, &str, &[ToolAnnotation]) -> Vec<String>,
}

/// Every loader the candidate validator exercises, in run order.
///
/// This is the loader coverage inventory: the config
/// tests assert one bad-candidate row per entry, so a loader can never
/// be dropped from validation silently — a new key's loader must land
/// here AND in the test table, or the inventory comparison fails.
const LOADERS: &[ConfigLoader] = &[
    ConfigLoader {
        name: "workflow",
        check: loader_workflow,
    },
    ConfigLoader {
        name: "status_oslc_state",
        check: loader_status_oslc_state,
    },
    ConfigLoader {
        name: "types",
        check: loader_types,
    },
    ConfigLoader {
        name: "archive",
        check: loader_archive,
    },
    ConfigLoader {
        name: "doc_sections",
        check: loader_doc_sections,
    },
    ConfigLoader {
        name: "schema",
        check: loader_schema,
    },
    ConfigLoader {
        name: "doc_types.dir",
        check: loader_doc_type_dirs,
    },
    ConfigLoader {
        name: "disabled_templates",
        check: loader_disabled_templates,
    },
    ConfigLoader {
        name: "lint.blocks",
        check: loader_lint_blocks,
    },
    ConfigLoader {
        name: "index.auto",
        check: loader_index_auto,
    },
    ConfigLoader {
        name: "graph.stale_policy",
        check: loader_graph_stale_policy,
    },
    ConfigLoader {
        name: "deps",
        check: loader_deps,
    },
    ConfigLoader {
        name: "conformance",
        check: loader_conformance,
    },
    ConfigLoader {
        name: "projects",
        check: loader_projects,
    },
    ConfigLoader {
        name: "tools",
        check: loader_tools,
    },
    ConfigLoader {
        name: "paths",
        check: loader_paths,
    },
    ConfigLoader {
        name: "managed_paths",
        check: loader_managed_paths,
    },
    ConfigLoader {
        name: "git_links",
        check: loader_git_links,
    },
    ConfigLoader {
        name: "id_length",
        check: loader_id_length,
    },
    ConfigLoader {
        name: "block_shapes",
        check: loader_block_shapes,
    },
    ConfigLoader {
        name: "block_keys",
        check: loader_block_keys,
    },
];

/// The loader names the candidate validator runs, in order — the
/// coverage inventory the config tests walk.
pub fn validated_loaders() -> impl Iterator<Item = &'static str> {
    LOADERS.iter().map(|loader| loader.name)
}

/// Collapse a one-shot loader outcome into findings.
fn loader_finding(outcome: Result<impl Sized, impl std::fmt::Display>) -> Vec<String> {
    outcome
        .err()
        .map_or_default(|error| vec![error.to_string()])
}

/// Parse the candidate as a top-level mapping (lenient: parse failures
/// are the mapping-based loaders' findings, not this helper's).
fn candidate_mapping(text: &str) -> Option<Mapping> {
    serde_yaml::from_str::<Mapping>(text).ok()
}

fn loader_workflow(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    loader_finding(crate::workflow::StatusMachine::load_from_config(text))
}

/// Validate the `status_oslc_state:` declaration against the core
/// mapping. The mapping is fixed by the core (each status refines exactly
/// one `oslc_cm:State` individual, or none), so a declared block may only
/// mirror it: a divergent value, an unknown or extension-less status, or
/// a missing entry is refused loudly — nothing may silently declare a
/// state nask does not mean.
fn loader_status_oslc_state(
    _vault: &Vault,
    text: &str,
    _annotations: &[ToolAnnotation],
) -> Vec<String> {
    let Some(declared) = candidate_mapping(text).and_then(|mapping| {
        mapping
            .get(Value::String("status_oslc_state".to_string()))
            .cloned()
    }) else {
        return Vec::new();
    };
    let Some(declared) = declared.as_mapping() else {
        return vec!["expected a mapping of status to oslc_cm:State individual".to_string()];
    };
    let mut findings = Vec::new();
    for (key, value) in declared {
        let Some(status_name) = key.as_str() else {
            findings.push(format!("non-string status key: {}", render_value(key)));
            continue;
        };
        let Ok(status) = status_name.parse::<crate::issue::IssueStatus>() else {
            findings.push(format!(
                "unknown status {status_name:?} (valid: {})",
                crate::issue::ALL_STATUSES
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            continue;
        };
        match (status.oslc_state(), value.as_str()) {
            (Some(expected), Some(actual)) if actual == expected.as_str() => {}
            (Some(expected), _) => findings.push(format!(
                "{status_name}: {} is not the core mapping — {status_name} refines \
                 {expected} and the mapping is fixed by the core",
                render_value(value)
            )),
            (None, _) => findings.push(format!(
                "{status_name}: {status_name} has no standard super-state — remove the entry"
            )),
        }
    }
    for status in crate::issue::ALL_STATUSES {
        let Some(expected) = status.oslc_state() else {
            continue;
        };
        let declared_here = declared
            .keys()
            .any(|candidate| candidate.as_str() == Some(status.to_string().as_str()));
        if !declared_here {
            findings.push(format!(
                "the declaration omits {status}: {expected} — the core mapping must be \
                 declared in full"
            ));
        }
    }
    findings
}

fn loader_types(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    loader_finding(crate::workflow::TypeMachine::load_from_config(text))
}

fn loader_archive(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    loader_finding(crate::archive::ArchiveConfig::load_from_config(text))
}

fn loader_doc_sections(vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    let known_types = vault_doc_type_names(vault, text);
    loader_finding(
        crate::doc_sections::DocSectionsConfig::load_from_config_with_known_types(
            text,
            known_types.as_ref(),
        ),
    )
}

fn loader_schema(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    // The placement key is validated by its own loader and is not part of
    // the manifest struct.
    let outcome = crate::schema::SchemaConfig::load_from_config(&without_doc_type_dirs(text))
        .and_then(|config| {
            let mut schema = crate::schema::builtin_schema();
            crate::schema::apply_doc_type_overrides(&mut schema, &config)
        });
    loader_finding(outcome)
}

fn loader_doc_type_dirs(
    _vault: &Vault,
    text: &str,
    _annotations: &[ToolAnnotation],
) -> Vec<String> {
    let Some(block) = candidate_mapping(text)
        .and_then(|mapping| mapping.get(Value::String("doc_types".to_string())).cloned())
        .and_then(|value| value.as_mapping().cloned())
    else {
        return Vec::new();
    };
    // The declared names of this candidate config: a placement-only entry
    // is stripped before the manifest parser sees it, so a name is
    // declared only by an entry that carries its shape. A shape error
    // suppresses the name check — that loader already names the entry.
    let declared_names: Option<std::collections::BTreeSet<String>> =
        crate::schema::SchemaConfig::load_from_config(&without_doc_type_dirs(text))
            .ok()
            .map(|config| config.doc_types.into_keys().collect());
    let builtin = crate::schema::builtin_schema();
    let mut findings = Vec::new();
    for (name, value) in &block {
        let Some(name) = name.as_str() else {
            continue;
        };
        let Some(directory) = value
            .as_mapping()
            .and_then(|entry| entry.get(Value::String("dir".to_string())))
        else {
            continue;
        };
        let Some(directory) = directory.as_str() else {
            findings.push(format!(
                "doc_types.{name}.dir must be a relative directory under the docs root, found: {}",
                render_value(directory)
            ));
            continue;
        };
        if let Some(reason) = declaration_refusal(name, directory) {
            findings.push(reason);
            continue;
        }
        if let Some(declared) = &declared_names
            && !builtin.doc_types.contains_key(name)
            && !declared.contains(name)
        {
            findings.push(format!(
                "doc_types.{name}.dir names no doc type: dir places a type that exists, and \
                 this name declares none — check the spelling, declare the type's shape under \
                 doc_types.{name}, or remove the key"
            ));
        }
    }
    findings
}

fn loader_disabled_templates(
    _vault: &Vault,
    text: &str,
    _annotations: &[ToolAnnotation],
) -> Vec<String> {
    loader_finding(crate::template::disabled_templates_from_config(text))
}

fn loader_lint_blocks(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    loader_finding(crate::lint_block::parse_blocks_mode(text))
}

fn loader_index_auto(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    let Some(value) = candidate_mapping(text).and_then(|mapping| {
        mapping
            .get(Value::String("index".to_string()))
            .and_then(Value::as_mapping)
            .and_then(|block| block.get(Value::String("auto".to_string())))
            .cloned()
    }) else {
        return Vec::new();
    };
    if value.is_bool() {
        return Vec::new();
    }
    vec![format!(
        "must be a boolean, found: {}",
        render_value(&value)
    )]
}

fn loader_graph_stale_policy(
    _vault: &Vault,
    text: &str,
    _annotations: &[ToolAnnotation],
) -> Vec<String> {
    let Some(value) = candidate_mapping(text).and_then(|mapping| {
        mapping
            .get(Value::String("graph".to_string()))
            .and_then(Value::as_mapping)
            .and_then(|block| block.get(Value::String("stale_policy".to_string())))
            .cloned()
    }) else {
        return Vec::new();
    };
    match value.as_str() {
        Some(policy) => crate::graph::StalePolicy::parse(policy)
            .err()
            .map_or_default(|error| {
                vec![
                    error
                        .to_string()
                        .trim_start_matches("graph.stale_policy ")
                        .to_string(),
                ]
            }),
        None => vec![format!("must be a string, found: {}", render_value(&value))],
    }
}

/// The `deps:` check: the close-gating enum must be one of its values
/// (the runtime loader refuses an unknown one).
fn loader_deps(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    let Some(value) = candidate_mapping(text).and_then(|mapping| {
        mapping
            .get(Value::String("deps".to_string()))
            .and_then(Value::as_mapping)
            .and_then(|block| block.get(Value::String("close_gating".to_string())))
            .cloned()
    }) else {
        return Vec::new();
    };
    match value.as_str() {
        Some(mode) if crate::close_guard::CloseGating::parse(mode).is_some() => Vec::new(),
        Some(mode) => vec![format!("must be off, report, or block, found: {mode}")],
        None => vec![format!("must be a string, found: {}", render_value(&value))],
    }
}

/// The `conformance:` value check: a severity key must hold a spelling
/// the severity parser accepts, `writes` one of its two policies, and
/// `strict` a boolean. The runtime readers default an unparseable value
/// silently (a severity to its per-rule default, `writes` to `report`,
/// `strict` to `false`), so this loader is where a typo becomes loud —
/// the editor schema already rejects it, and the checker must agree.
///
/// The key set is derived from the registry (every `conformance.` row's
/// declared kind), so a conformance key added later arrives covered; the
/// severity rows are decided by their parser rather than by the row's
/// listed values, because the parser also accepts the legacy `warning`
/// alias the row does not list.
fn loader_conformance(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    let Some(block) = candidate_mapping(text).and_then(|mapping| {
        mapping
            .get(Value::String("conformance".to_string()))
            .and_then(Value::as_mapping)
            .cloned()
    }) else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for entry in REGISTRY {
        let Some(key) = entry.key.strip_prefix("conformance.") else {
            continue;
        };
        let Some(value) = block.get(Value::String(key.to_string())) else {
            continue;
        };
        let path = format!("conformance.{key}");
        match entry.kind {
            ConfigKind::Enum(values) if values == SEVERITY_VALUES => match value.as_str() {
                Some(found) if crate::conformance::RuleSeverity::parse(found).is_some() => {}
                Some(found) => findings.push(format!(
                    "{path}: must be a severity (error, warn, warning, or silent), found: {found}"
                )),
                None => findings.push(format!(
                    "{path}: must be a string, found: {}",
                    render_value(value)
                )),
            },
            ConfigKind::Enum(values) => match value.as_str() {
                Some(found) if values.contains(&found) => {}
                Some(found) => findings.push(format!(
                    "{path}: must be one of {}, found: {found}",
                    values.join(" / ")
                )),
                None => findings.push(format!(
                    "{path}: must be a string, found: {}",
                    render_value(value)
                )),
            },
            ConfigKind::Bool if !value.is_bool() => findings.push(format!(
                "{path}: must be a boolean, found: {}",
                render_value(value)
            )),
            _ => {}
        }
    }
    findings
}

/// The block-shape check: every known block key present but not a mapping
/// is loud ([`block_shape_findings`]).
fn loader_block_shapes(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    block_shape_findings(text)
}

/// The key-placement check: unknown keys inside known blocks and misplaced
/// top-level block keys are loud ([`block_key_findings`]).
fn loader_block_keys(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    block_key_findings(text)
}

fn loader_projects(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    let Some(value) = candidate_mapping(text)
        .and_then(|mapping| mapping.get(Value::String("projects".to_string())).cloned())
    else {
        return Vec::new();
    };
    if let Some(items) = value.as_sequence() {
        return if items
            .iter()
            .any(|item| !item.is_string() || item.as_str().is_some_and(|s| s.trim().is_empty()))
        {
            vec!["entries must be non-empty strings".to_string()]
        } else {
            Vec::new()
        };
    }
    vec![format!(
        "must be a list of strings, found: {}",
        render_value(&value)
    )]
}

/// The `tools:` block check: parse the block, then validate every name
/// against the caller's known-tool table (the fatal unknown-name posture).
fn loader_tools(_vault: &Vault, text: &str, annotations: &[ToolAnnotation]) -> Vec<String> {
    let Some(block) = candidate_mapping(text)
        .and_then(|mapping| mapping.get(Value::String("tools".to_string())).cloned())
    else {
        return Vec::new();
    };
    let Some(block) = block.as_mapping() else {
        return vec!["must be a mapping".to_string()];
    };
    let Ok(block_yaml) = serde_yaml::to_string(block) else {
        return vec!["cannot be serialized".to_string()];
    };
    let config: ToolGatingConfig = match serde_yaml::from_str(&block_yaml) {
        Ok(config) => config,
        Err(error) => return vec![error.to_string()],
    };
    ToolFilter::new(config, annotations)
        .err()
        .map_or_default(|error| vec![error.to_string()])
}

/// The `paths:` check: resolve the candidate roots (env first, then the
/// candidate, then the default) and run the same content-root overlap
/// checks discovery runs.
fn loader_paths(vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    let paths_block = candidate_mapping(text).and_then(|mapping| {
        mapping
            .get(Value::String("paths".to_string()))
            .and_then(Value::as_mapping)
            .cloned()
    });
    let resolve = |key: &str, env: &str, default_name: &str| -> PathBuf {
        if let Some(value) = env_value(env) {
            let path = PathBuf::from(value);
            return if path.is_absolute() {
                path
            } else {
                vault.root.join(path)
            };
        }
        if let Some(value) = paths_block
            .as_ref()
            .and_then(|block| block.get(Value::String(key.to_string())))
            .and_then(Value::as_str)
        {
            let path = PathBuf::from(value);
            return if path.is_absolute() {
                path
            } else {
                vault.root.join(path)
            };
        }
        vault.root.join(default_name)
    };
    let docs = resolve("docs", "NASK_DOCS_DIR", "docs");
    let issues = resolve("issues", "NASK_ISSUES_DIR", "issues");
    crate::vault::content_roots_error(&vault.root, &docs, &issues)
        .map_or_default(|message| vec![message])
}

/// The `git_links:` check: run the loader on the candidate
/// text so a value it hard-fails on is rejected before any write.
fn loader_git_links(vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    crate::git_links::load_config_text(text, &vault.prefix, ".nask/nask.yaml")
        .err()
        .map_or_default(|error| vec![error.to_string()])
}

/// The `id_length` rejection: the id generator refuses the
/// key loudly, so the validator must surface it too.
fn loader_id_length(_vault: &Vault, text: &str, _annotations: &[ToolAnnotation]) -> Vec<String> {
    crate::ids::reject_id_length_text(text)
        .err()
        .map_or_default(|error| vec![error.to_string()])
}

/// The registry grouped by domain, registry order preserved.
#[must_use]
pub fn registry_by_domain() -> BTreeMap<&'static str, Vec<&'static ConfigEntry>> {
    let mut grouped: BTreeMap<&'static str, Vec<&'static ConfigEntry>> = BTreeMap::new();
    for entry in REGISTRY {
        grouped.entry(entry.domain.label()).or_default().push(entry);
    }
    grouped
}

/// Render the `nask://config/reference` page from [`REGISTRY`] — the
/// page IS the table, so it can never drift from `config list`.
///
/// Dynamic rows render with `<...>` placeholders; their concrete
/// instances come from the file. The page is a static bundled-style
/// reference (identical bytes for every vault), so it caches like the
/// other static references.
#[must_use]
pub fn reference_page() -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    out.push_str("# Configuration reference\n\n");
    out.push_str(
        "Every key `nask.yaml` can carry, generated from the same registry that drives\n\
         `nask config list`. **Set** is the\n\
         writeability verdict: `set` (scalar writes), `set-list` (`--add`/`--remove`),\n\
         `file` (file authoring only), `read-only` (init-owned), or `rejected`.\n\
         Unknown keys are rejected at the points that check them: `nask config check`,\n\
         `nask vault doctor`, and config writes fail on an unknown key at the top\n\
         level or inside every closed block (`paths`, `archive`, `conformance`,\n\
         `deps`, `index`, `lint`, `tools`, `git_links`, `graph`). Ordinary commands\n\
         load the recognised keys and proceed; `nask config list` reports\n\
         unrecognised keys. The\n\
         open-ended namespaces (`types`, `issue_fields`, `doc_types`,\n\
         `doc_sections`, `managed_paths`, `status_oslc_state`,\n\
         `tools.clients`) keep a tolerant child level — the child name is the\n\
         user's to choose, except in `status_oslc_state`, which is keyed by the\n\
         core status names — with their entry shapes closed, except a\n\
         `tools.clients.<id>` entry, whose shape is open: an unknown sub-key is\n\
         tolerated there. The `version:` marker is reserved for a format\n\
         change.\n\n",
    );
    for (domain, entries) in registry_by_domain() {
        let _ = writeln!(out, "## {domain}\n");
        out.push_str("| Key | Kind | Default | Set | Strictness | Effect |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- |\n");
        for entry in entries {
            let kind = match entry.kind.values() {
                Some(values) => format!("enum: {}", values.join(" / ")),
                None => entry.kind.label().to_string(),
            };
            let default = entry.default.unwrap_or("—");
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} |",
                entry.key,
                kind,
                default,
                entry.set_ability.label(),
                entry.strictness.label(),
                entry.effect
            );
        }
        out.push('\n');
        if domain == ConfigDomain::Archive.label() {
            render_retired_archive_keys(&mut out);
        }
    }
    let _ = writeln!(
        out,
        "Env shadows (`{}`)\nwin over the file; `nask config where` lists the ones in effect.",
        ENV_SHADOWS.join("` / `")
    );
    out
}

/// Render the retired `archive:` keys beneath the live archive table: each
/// key is listed with the route text the config loader refuses it with.
fn render_retired_archive_keys(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("### Retired keys\n\n");
    for retired in crate::archive::RETIRED_ARCHIVE_KEYS {
        let path = format!("archive.{}", retired.key);
        let message = crate::archive::retired_key_message(retired);
        let rendered = message
            .strip_prefix(&path)
            .map_or_else(|| message.clone(), |rest| format!("`{path}`{rest}"));
        let _ = writeln!(out, "- {rendered}");
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]

    use std::fs;
    use std::path::Path;

    use super::{
        ManagedPathEntry, ManagedPathRepair, ManagedPathsCheck, PlacementTable,
        REGISTER_DOC_TYPE_LOCATIONS, REGISTER_DOC_TYPES, doc_type_dir, is_register_doc_type,
        managed_path_findings, managed_paths_check, managed_paths_register,
        register_doc_type_legal_locations,
    };
    use crate::vault::Vault;

    /// A fresh vault whose root is a scratch directory.
    fn scratch_vault(name: &str) -> Vault {
        let dir = crate::test_support::scratch_path(format!(
            "nask-managed-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Vault::init(&dir, "TEST").unwrap()
    }

    /// Write one fixture file (parent directories created).
    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    /// Render a well-formed register block from `(key, type)` pairs.
    fn block(entries: &[(&str, &str)]) -> String {
        use std::fmt::Write as _;
        entries.iter().fold(
            String::from("managed_paths:\n"),
            |mut text, (key, value)| {
                let _ = writeln!(text, "  {key}: {value}");
                text
            },
        )
    }

    /// Whether a `git` binary is available (the skip gate for the
    /// gitignore rows).
    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// `git init` in the fixture root.
    fn git_init(root: &Path) {
        let status = std::process::Command::new("git")
            .current_dir(root)
            .args(["init", "-q"])
            .status()
            .expect("git init");
        assert!(status.success(), "git init must succeed");
    }

    /// Check the fixture against `yaml`.
    fn check(vault: &Vault, yaml: &str) -> ManagedPathsCheck {
        managed_paths_check(vault, yaml)
    }

    /// The built-in placement table: the four families, the two ruled
    /// exceptions, and no placement for the register types or an unknown
    /// name.
    #[test]
    fn doc_type_dir_answers_the_builtin_placement_table() {
        let vault = scratch_vault("doc-type-dir");
        for (doc_type, directory) in [
            ("adr", "adr"),
            ("research-note", "research"),
            ("doc", "knowledge"),
            ("decision-brief", "knowledge"),
            ("runbook", "knowledge"),
            ("api-reference", "engineering"),
            ("design-doc", "engineering"),
            ("research-brief", "research"),
            ("plan", "planning"),
            ("prd", "planning"),
        ] {
            assert_eq!(
                doc_type_dir(&vault, doc_type),
                Some(vault.docs_dir().join(directory)),
                "{doc_type}"
            );
        }
        for doc_type in [
            "changelog",
            "contributing-guide",
            "code-of-conduct",
            "security-policy",
            "vulnerability-advisory",
            "agents",
            "raw",
            "issue",
            "",
            "nope",
        ] {
            assert_eq!(doc_type_dir(&vault, doc_type), None, "{doc_type:?}");
        }
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The consumer-fixed legal-location table covers exactly the six
    /// register types `REGISTER_DOC_TYPES` names, and a register type still
    /// carries no placement directory.
    #[test]
    fn register_doc_type_legal_locations_cover_the_register_table() {
        let vault = scratch_vault("register-legal-locations");
        let mut table_types: Vec<&str> = REGISTER_DOC_TYPE_LOCATIONS
            .iter()
            .map(|(name, _)| *name)
            .collect();
        table_types.sort_unstable();
        let mut register_types = REGISTER_DOC_TYPES.to_vec();
        register_types.sort_unstable();
        assert_eq!(table_types, register_types);
        for doc_type in REGISTER_DOC_TYPES {
            assert!(is_register_doc_type(doc_type), "{doc_type}");
        }
        for expected in [
            (
                "contributing-guide",
                vec![
                    ".github/CONTRIBUTING.md",
                    "CONTRIBUTING.md",
                    "docs/CONTRIBUTING.md",
                ],
            ),
            (
                "code-of-conduct",
                vec![
                    ".github/CODE_OF_CONDUCT.md",
                    "CODE_OF_CONDUCT.md",
                    "docs/CODE_OF_CONDUCT.md",
                ],
            ),
            (
                "security-policy",
                vec![".github/SECURITY.md", "SECURITY.md", "docs/SECURITY.md"],
            ),
            ("agents", vec!["AGENTS.md"]),
            ("changelog", vec!["CHANGELOG.md"]),
            ("vulnerability-advisory", Vec::new()),
        ] {
            let (doc_type, locations) = expected;
            assert_eq!(
                register_doc_type_legal_locations(&vault, doc_type),
                Some(
                    locations
                        .iter()
                        .map(|location| (*location).to_string())
                        .collect()
                ),
                "{doc_type}"
            );
            assert_eq!(
                doc_type_dir(&vault, doc_type),
                None,
                "{doc_type} carries no placement directory"
            );
        }
        for doc_type in ["doc", "adr", "research-note", "raw", "issue", "", "nope"] {
            assert!(!is_register_doc_type(doc_type), "{doc_type:?}");
            assert_eq!(
                register_doc_type_legal_locations(&vault, doc_type),
                None,
                "{doc_type:?}"
            );
        }
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The docs-root member of a register type's legal set resolves against
    /// the configured docs root, never the literal `docs`.
    #[test]
    fn register_legal_locations_follow_the_configured_docs_root() {
        let dir = crate::test_support::scratch_path(format!(
            "nask-managed-legal-root-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let _seeded = Vault::init(&dir, "TEST").unwrap();
        fs::write(
            dir.join(".nask/nask.yaml"),
            "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
        )
        .unwrap();
        let vault = Vault::discover(&dir).unwrap();
        assert_eq!(
            register_doc_type_legal_locations(&vault, "contributing-guide"),
            Some(vec![
                ".github/CONTRIBUTING.md".to_string(),
                "CONTRIBUTING.md".to_string(),
                "notes/CONTRIBUTING.md".to_string(),
            ])
        );
        assert_eq!(
            register_doc_type_legal_locations(&vault, "agents"),
            Some(vec!["AGENTS.md".to_string()])
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// A declared `doc_types.<name>.dir` overrides the built-in family
    /// for the four placement families. A refused declaration — an unsafe
    /// value, a register type, a `research-note` outside `research` —
    /// never reaches a path, so the built-in directory applies.
    #[test]
    fn a_declared_dir_overrides_the_builtin_family() {
        let vault = scratch_vault("doc-type-dir-declared");
        write(
            &vault.root,
            ".nask/nask.yaml",
            "doc_types:\n  doc:\n    dir: reference\n  adr:\n    dir: adrs\n  \
             research-note:\n    dir: research/notes\n  plan:\n    dir: ../escape\n  \
             changelog:\n    dir: knowledge\n",
        );
        assert_eq!(
            doc_type_dir(&vault, "doc"),
            Some(vault.docs_dir().join("reference"))
        );
        assert_eq!(
            doc_type_dir(&vault, "adr"),
            Some(vault.docs_dir().join("adrs"))
        );
        assert_eq!(
            doc_type_dir(&vault, "research-note"),
            Some(vault.docs_dir().join("research")),
            "a research-note outside `research` is refused, so the built-in applies"
        );
        // An unsafe or register declaration is refused by the config
        // checker and never reaches a path.
        assert_eq!(
            doc_type_dir(&vault, "plan"),
            Some(vault.docs_dir().join("planning"))
        );
        assert_eq!(
            doc_type_dir(&vault, "changelog"),
            None,
            "a register type has no placement"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The per-operation table is a snapshot: a write takes effect for the
    /// next table, never for one already built, so an operation cannot mix
    /// two config states.
    #[test]
    fn the_placement_table_is_a_snapshot_per_operation() {
        let vault = scratch_vault("placement-table");
        write(
            &vault.root,
            ".nask/nask.yaml",
            "doc_types:\n  doc:\n    dir: reference\n",
        );
        let first = PlacementTable::load(&vault);
        assert_eq!(first.dir("doc"), Some(vault.docs_dir().join("reference")));
        assert_eq!(
            first.dir("architecture"),
            Some(vault.docs_dir().join("engineering"))
        );
        assert_eq!(first.dir("changelog"), None);

        write(
            &vault.root,
            ".nask/nask.yaml",
            "doc_types:\n  doc:\n    dir: guides\n",
        );
        assert_eq!(
            first.dir("doc"),
            Some(vault.docs_dir().join("reference")),
            "a built table keeps the state it read"
        );
        let second = PlacementTable::load(&vault);
        assert_eq!(
            second.dir("doc"),
            Some(vault.docs_dir().join("guides")),
            "a new operation reads the written config"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    // ── the configuration-string half (fatal) ──────────────────────────

    #[test]
    fn an_absent_register_is_empty_and_clean() {
        let vault = scratch_vault("absent");
        for yaml in ["", "prefix: TEST\n", "managed_paths: {}\n"] {
            let checked = check(&vault, yaml);
            assert!(checked.loaded(), "{yaml:?}: {}", checked.fatals[0]);
            assert_eq!(checked.register.len(), 0);
            assert_eq!(checked.findings, Vec::new(), "{yaml:?}");
        }
    }

    #[test]
    fn a_malformed_block_is_fatal() {
        let vault = scratch_vault("malformed");
        for candidate in [
            "managed_paths: raw\n",
            "managed_paths:\n  - README.md\n",
            "managed_paths:\n",
            "managed_paths: 5\n",
        ] {
            let checked = check(&vault, candidate);
            assert!(!checked.loaded(), "{candidate:?} must be fatal");
            let message = &checked.fatals[0];
            assert!(
                message.contains("managed_paths") && message.contains("mapping"),
                "{candidate:?}: {message}"
            );
            assert_eq!(
                checked.findings,
                Vec::new(),
                "{candidate:?}: a fatal suppresses the findings"
            );
        }
    }

    #[test]
    fn key_shape_violations_are_fatal() {
        let vault = scratch_vault("shape");
        for key in [
            "./README.md",
            "../README.md",
            "docs/../README.md",
            "/README.md",
            "a\\b.md",
            "C:/README.md",
            "README",
            "README.MD",
            "a//b.md",
            "a/./b.md",
        ] {
            let checked = check(&vault, &block(&[(key, "raw")]));
            assert!(!checked.loaded(), "{key:?} must be a shape fatal");
            let message = &checked.fatals[0];
            assert!(
                message.contains(key) && message.contains("vault-root-relative"),
                "{key:?}: {message}"
            );
        }
    }

    #[test]
    fn a_value_must_be_one_declared_doc_type() {
        let vault = scratch_vault("value");
        for candidate in [
            "managed_paths:\n  README.md: [raw]\n",
            "managed_paths:\n  README.md:\n",
            "managed_paths:\n  README.md: 5\n",
            "managed_paths:\n  README.md: \"\"\n",
            "managed_paths:\n  README.md: \"   \"\n",
        ] {
            let checked = check(&vault, candidate);
            assert!(!checked.loaded(), "{candidate:?} must be fatal");
            let message = &checked.fatals[0];
            assert!(message.contains("README.md"), "{candidate:?}: {message}");
            assert!(
                message.contains("doc type"),
                "{candidate:?}: the message names the declared-type rule: {message}"
            );
        }
    }

    #[test]
    fn duplicate_keys_are_fatal_before_yaml_can_collapse_them() {
        let vault = scratch_vault("duplicate");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let candidate = "managed_paths:\n  README.md: raw\n  README.md: raw\n";
        let checked = check(&vault, candidate);
        assert!(!checked.loaded(), "a duplicate key must be fatal");
        assert_eq!(checked.fatals.len(), 1, "{:?}", checked.fatals);
        let message = &checked.fatals[0];
        assert!(
            message.contains("README.md") && message.contains("duplicate"),
            "{message}"
        );
    }

    #[test]
    fn a_non_string_register_key_is_fatal() {
        let vault = scratch_vault("non-string-key");
        let checked = check(&vault, "managed_paths:\n  5: raw\n");
        assert!(!checked.loaded(), "a non-string key is not a path");
        assert!(
            checked.fatals[0].contains('5') && checked.fatals[0].contains("string"),
            "{:?}",
            checked.fatals
        );
    }

    #[test]
    fn a_repeated_register_block_is_fatal_once() {
        let vault = scratch_vault("blocks");
        let candidate = "managed_paths:\n  README.md: raw\nmanaged_paths:\n  AGENTS.md: raw\n";
        let checked = check(&vault, candidate);
        assert!(!checked.loaded());
        assert_eq!(checked.fatals.len(), 1, "{:?}", checked.fatals);
        assert!(
            checked.fatals[0].contains("more than once"),
            "{:?}",
            checked.fatals
        );
    }

    #[test]
    fn a_case_only_pair_is_fatal_on_every_platform() {
        let vault = scratch_vault("case-pair");
        let checked = check(
            &vault,
            &block(&[("README.md", "raw"), ("readme.md", "raw")]),
        );
        assert!(!checked.loaded(), "a case-only pair must be fatal");
        assert_eq!(checked.fatals.len(), 1, "{:?}", checked.fatals);
        let message = &checked.fatals[0];
        assert!(
            message.contains("README.md")
                && message.contains("readme.md")
                && message.contains("case"),
            "{message}"
        );
    }

    #[test]
    fn a_path_inside_a_content_root_is_fatal() {
        let vault = scratch_vault("content-root");
        for (key, root) in [
            ("docs/README.md", "docs"),
            ("issues/NASK-000001-x.md", "issues"),
        ] {
            // The file exists and would resolve: the content-root class
            // still wins, and no filesystem finding is reported.
            write(vault.root.as_path(), key, "# Doc\n");
            let checked = check(&vault, &block(&[(key, "raw")]));
            assert!(!checked.loaded(), "{key:?} must be a content-root fatal");
            assert!(
                checked.findings.is_empty(),
                "{key:?}: a fatal suppresses the findings"
            );
            let message = &checked.fatals[0];
            assert!(
                message.contains(key)
                    && message.contains(&format!("content root ({root})"))
                    && message.contains("content root"),
                "{key:?}: {message}"
            );
            assert!(
                !message.contains(&vault.root.display().to_string()),
                "{key:?}: the content root is vault-relative: {message}"
            );
        }
    }

    #[test]
    fn a_non_raw_declared_type_is_admitted() {
        let vault = scratch_vault("admitted-type");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("README.md", "readme")]));
        assert!(
            checked.loaded(),
            "a non-raw type must load: {:?}",
            checked.fatals
        );
        assert!(checked.fatals.is_empty(), "{:?}", checked.fatals);
        assert!(checked.findings.is_empty(), "{:?}", checked.findings);
        assert_eq!(
            checked.register.get("README.md").unwrap().declared_type,
            "readme"
        );
    }

    #[test]
    fn the_register_types_are_admitted_by_the_loader() {
        let vault = scratch_vault("register-types");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        for doc_type in [
            "changelog",
            "contributing-guide",
            "code-of-conduct",
            "security-policy",
            "vulnerability-advisory",
            "agents",
        ] {
            let checked = check(&vault, &block(&[("README.md", doc_type)]));
            assert!(checked.loaded(), "{doc_type}: {:?}", checked.fatals);
            assert!(
                checked.findings.is_empty(),
                "{doc_type}: {:?}",
                checked.findings
            );
        }
    }

    #[test]
    fn a_custom_declared_type_is_admitted() {
        let vault = scratch_vault("custom-type");
        write(
            &vault.root,
            ".nask/nask.yaml",
            "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n",
        );
        write(vault.root.as_path(), "ARTICLE.md", "# Article\n");
        let checked = check(&vault, &block(&[("ARTICLE.md", "article")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert!(checked.findings.is_empty(), "{:?}", checked.findings);
    }

    #[test]
    fn an_unknown_declared_type_is_a_finding_naming_the_type() {
        let vault = scratch_vault("unknown-type");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("README.md", "gone-type")]));
        assert!(
            checked.loaded(),
            "an unknown declared type is not a load error: {:?}",
            checked.fatals
        );
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-UNKNOWN-TYPE");
        assert!(!finding.warn, "an unknown declared type is a plain finding");
        assert_eq!(finding.repair, ManagedPathRepair::None);
        let rendered = finding.to_string();
        assert!(
            rendered.contains("README.md") && rendered.contains("gone-type"),
            "{rendered}"
        );
        for forbidden in ["band", "NASK-", "ADR-"] {
            assert!(
                !rendered.contains(forbidden),
                "internal vocabulary {forbidden:?} in a user-facing finding: {rendered}"
            );
        }
    }

    #[test]
    fn a_stale_entry_adds_no_unknown_type_row_and_unknown_type_keeps_filesystem_findings() {
        let vault = scratch_vault("unknown-stale");
        let checked = check(&vault, &block(&[("GONE.md", "gone-type")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-STALE");
    }

    #[test]
    fn a_schema_load_failure_suppresses_the_unknown_type_finding() {
        let vault = scratch_vault("unknown-bad-schema");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        write(
            &vault.root,
            ".nask/nask.yaml",
            "doc_types:\n  readme:\n    fields:\n      title:\n        kind: mandatory\n    \
             sections:\n      - name: \"Highlights\"\n        level: 9\n        kind: required\n",
        );
        let checked = check(&vault, &block(&[("README.md", "gone-type")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert!(
            checked.findings.is_empty(),
            "a schema that cannot load must not produce a false unknown-type row: {:?}",
            checked.findings
        );
    }

    #[test]
    fn every_fatal_names_its_key_in_register_order_and_none_is_suppressed() {
        let vault = scratch_vault("order");
        let candidate = block(&[
            ("../first.md", "raw"),
            ("second.md", ""),
            ("third.md", "raw"),
            ("./fourth.md", "raw"),
        ]);
        let checked = check(&vault, &candidate);
        assert!(!checked.loaded());
        assert_eq!(checked.fatals.len(), 3, "{:?}", checked.fatals);
        assert!(
            checked.fatals[0].contains("../first.md"),
            "{:?}",
            checked.fatals
        );
        assert!(
            checked.fatals[1].contains("second.md"),
            "{:?}",
            checked.fatals
        );
        assert!(
            checked.fatals[2].contains("./fourth.md"),
            "{:?}",
            checked.fatals
        );
        assert!(
            checked
                .fatals
                .iter()
                .all(|fatal| !fatal.contains("third.md")),
            "a sound entry carries no fatal: {:?}",
            checked.fatals
        );
    }

    #[test]
    fn fatal_wins_and_the_filesystem_checks_short_circuit() {
        let vault = scratch_vault("fatal-wins");
        if !git_available() {
            return;
        }
        git_init(vault.root.as_path());
        write(vault.root.as_path(), ".gitignore", "README.md\n");
        // A wrongly shaped key that is also gitignored: one fatal, naming
        // the key once, and no finding.
        let checked = check(&vault, &block(&[("./README.md", "raw")]));
        assert!(!checked.loaded());
        assert_eq!(checked.fatals.len(), 1, "{:?}", checked.fatals);
        assert_eq!(
            checked.fatals[0].matches("./README.md").count(),
            1,
            "reported once: {:?}",
            checked.fatals
        );
        assert!(checked.findings.is_empty(), "{:?}", checked.findings);
        // The candidate validator carries the same single row.
        let findings = super::validate_text(&vault, &block(&[("./README.md", "raw")]), &[]);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].starts_with("managed_paths: "), "{findings:?}");
    }

    // ── the filesystem half (findings) ─────────────────────────────────

    #[test]
    fn a_missing_registered_file_is_a_stale_finding() {
        let vault = scratch_vault("stale");
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-STALE");
        assert!(!finding.warn, "a stale entry is a plain finding");
        assert!(finding.to_string().contains("README.md"), "{finding}");
        assert!(finding.to_string().contains("raw"), "{finding}");
        assert!(finding.to_string().contains("missing"), "{finding}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_component_is_a_finding_naming_component_and_canonical_path() {
        let vault = scratch_vault("symlink-dir");
        write(vault.root.as_path(), "real/README.md", "# Readme\n");
        std::os::unix::fs::symlink(vault.root.join("real"), vault.root.join("linked")).unwrap();
        let checked = check(&vault, &block(&[("linked/README.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-SYMLINK");
        let rendered = finding.to_string();
        assert!(rendered.contains("linked"), "{rendered}");
        assert!(
            rendered.contains("resolving to real)"),
            "the canonical path is vault-relative: {rendered}"
        );
        assert!(
            !rendered.contains(&vault.root.display().to_string()),
            "the finding names no absolute root: {rendered}"
        );

        // The file itself as the symlink is the same class.
        let vault = scratch_vault("symlink-file");
        write(vault.root.as_path(), "real.md", "# Real\n");
        std::os::unix::fs::symlink(vault.root.join("real.md"), vault.root.join("README.md"))
            .unwrap();
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-SYMLINK");
        let rendered = checked.findings[0].to_string();
        assert!(rendered.contains("resolving to real.md"), "{rendered}");
        assert!(
            !rendered.contains(&vault.root.display().to_string()),
            "the finding names no absolute root: {rendered}"
        );
    }

    #[test]
    fn a_gitignored_path_warns_rather_than_failing() {
        let vault = scratch_vault("gitignored");
        if !git_available() {
            return;
        }
        git_init(vault.root.as_path());
        write(vault.root.as_path(), ".gitignore", "README.md\n");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert!(checked.loaded(), "the vault opens: {:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-GITIGNORED");
        assert!(finding.warn, "gitignored is a warn finding");
        let rendered = finding.to_string();
        assert!(rendered.contains("README.md"), "{rendered}");
        assert!(
            rendered.contains("gitignore"),
            "the reason is named: {rendered}"
        );
    }

    #[test]
    fn a_case_mismatch_warns_and_no_key_is_rewritten() {
        let vault = scratch_vault("case-mismatch");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let yaml = block(&[("readme.md", "raw")]);
        let checked = check(&vault, &yaml);
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-CASE");
        assert!(finding.warn, "a case mismatch is a warn finding");
        let rendered = finding.to_string();
        assert!(rendered.contains("readme.md"), "{rendered}");
        assert!(rendered.contains("README.md"), "{rendered}");
        assert!(rendered.contains("case"), "{rendered}");
        // The load never rewrites the key.
        let register = managed_paths_register(&yaml);
        assert!(register.get("readme.md").is_some(), "{register:?}");
        assert!(register.get("README.md").is_none(), "{register:?}");
        assert_eq!(
            checked.register.get("readme.md").unwrap().declared_type,
            "raw"
        );
    }

    #[test]
    fn a_directory_is_not_a_document() {
        let vault = scratch_vault("directory");
        fs::create_dir_all(vault.root.join("guides.md")).unwrap();
        let checked = check(&vault, &block(&[("guides.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-DIRECTORY");

        // An ancestor that is a file, not a directory.
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("README.md/nested.md", "raw")]));
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-ANCESTOR");
    }

    #[test]
    fn frontmatter_at_byte_zero_is_a_finding_but_a_later_block_is_content() {
        let vault = scratch_vault("frontmatter");
        write(
            vault.root.as_path(),
            "README.md",
            "---\ntype: \"raw\"\ntitle: \"Readme\"\n---\n\n# Readme\n",
        );
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-FRONTMATTER");
        assert!(checked.findings[0].to_string().contains("byte 0"));

        // A fenced example containing `---` is body content.
        let vault = scratch_vault("frontmatter-later");
        write(
            vault.root.as_path(),
            "README.md",
            "# Readme\n\n```yaml\n---\ntype: raw\n---\n```\n",
        );
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert!(checked.findings.is_empty(), "{:?}", checked.findings);
    }

    #[test]
    fn a_hidden_registered_path_is_named_not_walked() {
        let vault = scratch_vault("hidden");
        write(
            vault.root.as_path(),
            ".github/PULL_REQUEST_TEMPLATE.md",
            "## What\n",
        );
        let yaml = block(&[(".github/PULL_REQUEST_TEMPLATE.md", "raw")]);
        let checked = check(&vault, &yaml);
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert!(
            checked.findings.is_empty(),
            "a named hidden path is admitted: {:?}",
            checked.findings
        );
        assert!(
            checked
                .register
                .get(".github/PULL_REQUEST_TEMPLATE.md")
                .is_some(),
            "the key is kept verbatim"
        );
        // The default walk still never sees it: `.github` is outside both
        // content roots and hidden entries are not walked.
        assert!(
            crate::index::markdown_files(&vault, &vault.root)
                .unwrap()
                .iter()
                .all(|path| path.file_name()
                    != Some(std::ffi::OsStr::new("PULL_REQUEST_TEMPLATE.md"))),
            "a default walk does not reach `.github`"
        );
    }

    #[test]
    fn a_register_key_is_user_data_and_never_a_block_key_finding() {
        let vault = scratch_vault("key-walk");
        write(vault.root.as_path(), "close_gating.md", "# Doc\n");
        write(vault.root.as_path(), "deps.md", "# Doc\n");
        let yaml = block(&[("close_gating.md", "raw"), ("deps.md", "raw")]);
        let findings = super::block_key_findings(&yaml);
        assert!(findings.is_empty(), "{findings:?}");
        let validated = super::validate_text(&vault, &yaml, &[]);
        assert!(validated.is_empty(), "{validated:?}");
    }

    #[test]
    fn findings_read_the_vault_config_file() {
        let vault = scratch_vault("from-file");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        fs::write(
            vault.root.join(".nask/nask.yaml"),
            format!("prefix: TEST\n{}", block(&[("README.md", "raw")])),
        )
        .unwrap();
        assert_eq!(managed_path_findings(&vault), Vec::new());
        fs::remove_file(vault.root.join("README.md")).unwrap();
        let findings = managed_path_findings(&vault);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "MANAGED-STALE");
    }

    #[test]
    fn a_stale_finding_names_the_moved_remedy_and_repairs_by_removal() {
        let vault = scratch_vault("stale-remedy");
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-STALE");
        assert_eq!(finding.repair, ManagedPathRepair::RemoveEntry);
        let rendered = finding.to_string();
        assert!(rendered.contains("README.md"), "{rendered}");
        assert!(rendered.contains("raw"), "{rendered}");
        assert!(
            rendered.contains("nask doc import <new-path> --type raw"),
            "the moved-file remedy uses the shipped command spelling: {rendered}"
        );
        assert!(!rendered.contains("--type <type>"), "{rendered}");
        assert!(rendered.contains("remove the entry"), "{rendered}");
        for forbidden in ["band", "NASK-", "ADR-", "A7"] {
            assert!(
                !rendered.contains(forbidden),
                "internal vocabulary {forbidden:?} in a user-facing finding: {rendered}"
            );
        }
    }

    #[test]
    fn a_gitignored_finding_repairs_by_removal() {
        let vault = scratch_vault("gitignored-repair");
        if !git_available() {
            return;
        }
        git_init(vault.root.as_path());
        write(vault.root.as_path(), ".gitignore", "README.md\n");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-GITIGNORED");
        assert!(finding.warn);
        assert_eq!(finding.repair, ManagedPathRepair::RemoveEntry);
    }

    #[test]
    fn the_case_finding_maps_both_states_to_their_repair() {
        let entry = ManagedPathEntry {
            key: "readme.md".to_string(),
            declared_type: "raw".to_string(),
        };
        let same = entry.case_finding("README.md", false);
        assert_eq!(same.rule, "MANAGED-CASE");
        assert!(same.warn);
        assert_eq!(
            same.repair,
            ManagedPathRepair::Rekey {
                on_disk_key: "README.md".to_string()
            }
        );
        let rendered = same.to_string();
        assert!(rendered.contains("readme.md"), "{rendered}");
        assert!(rendered.contains("README.md"), "{rendered}");
        assert!(rendered.contains("raw"), "{rendered}");
        assert!(rendered.contains("one file"), "{rendered}");
        assert!(rendered.contains("doctor fix"), "{rendered}");

        let variant = entry.case_finding("README.md", true);
        assert_eq!(variant.rule, "MANAGED-CASE");
        assert!(variant.warn);
        assert_eq!(variant.repair, ManagedPathRepair::None);
        let rendered = variant.to_string();
        assert!(rendered.contains("README.md"), "{rendered}");
        assert!(rendered.contains("raw"), "{rendered}");
        assert!(rendered.contains("stale"), "{rendered}");
        assert!(rendered.contains("not rewritten"), "{rendered}");
        assert!(
            rendered.contains("variant") || rendered.contains("offered"),
            "{rendered}"
        );
    }

    #[test]
    fn a_multi_component_case_variant_builds_the_full_on_disk_key() {
        let vault = scratch_vault("case-multi");
        write(vault.root.as_path(), "Guides/Notes/README.md", "# Readme\n");
        let yaml = block(&[("guides/notes/readme.md", "raw")]);
        let checked = check(&vault, &yaml);
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-CASE");
        assert!(finding.warn);
        assert_eq!(finding.repair, ManagedPathRepair::None);
        let rendered = finding.to_string();
        assert!(
            rendered.contains("Guides/Notes/README.md"),
            "the finding names the full on-disk variant key: {rendered}"
        );
        assert!(rendered.contains("stale"), "{rendered}");
        assert!(rendered.contains("raw"), "{rendered}");
    }

    #[test]
    fn a_same_file_case_spelling_that_is_not_a_register_key_is_report_only() {
        let entry = ManagedPathEntry {
            key: "readme.md".to_string(),
            declared_type: "raw".to_string(),
        };
        let finding = entry.case_finding("README.MD", false);
        assert_eq!(finding.rule, "MANAGED-CASE");
        assert!(finding.warn);
        assert_eq!(
            finding.repair,
            ManagedPathRepair::None,
            "a rekey to a spelling the key-shape fatal rejects is report-only"
        );
        let rendered = finding.to_string();
        assert!(rendered.contains("README.MD"), "{rendered}");
        assert!(rendered.contains("raw"), "{rendered}");
        assert!(rendered.contains(".md"), "{rendered}");
        assert!(
            rendered.contains("not rewritten") || rendered.contains("cannot"),
            "{rendered}"
        );
    }

    #[test]
    fn a_case_variant_directory_is_reported_as_a_directory() {
        let vault = scratch_vault("case-variant-directory");
        fs::create_dir_all(vault.root.join("README.md")).unwrap();
        let checked = check(&vault, &block(&[("readme.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-DIRECTORY");
        assert_eq!(checked.findings[0].repair, ManagedPathRepair::None);
    }

    #[test]
    fn a_case_variant_file_ancestor_is_reported_as_an_ancestor() {
        let vault = scratch_vault("case-variant-ancestor");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("readme.md/nested.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-ANCESTOR");
        assert_eq!(checked.findings[0].repair, ManagedPathRepair::None);
    }

    #[cfg(unix)]
    #[test]
    fn a_case_variant_symlink_is_reported_as_a_symlink() {
        let vault = scratch_vault("case-variant-symlink");
        write(vault.root.as_path(), "real.md", "# Real\n");
        std::os::unix::fs::symlink(vault.root.join("real.md"), vault.root.join("README.md"))
            .unwrap();
        let checked = check(&vault, &block(&[("readme.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-SYMLINK");
        assert_eq!(checked.findings[0].repair, ManagedPathRepair::None);
    }

    #[cfg(unix)]
    #[test]
    fn a_case_variant_ancestor_symlink_is_reported_as_a_symlink() {
        let vault = scratch_vault("case-variant-ancestor-symlink");
        write(vault.root.as_path(), "real/readme.md", "# Readme\n");
        std::os::unix::fs::symlink(vault.root.join("real"), vault.root.join("Guides")).unwrap();
        let checked = check(&vault, &block(&[("guides/readme.md", "raw")]));
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        assert_eq!(checked.findings[0].rule, "MANAGED-SYMLINK");
        assert_eq!(checked.findings[0].repair, ManagedPathRepair::None);
    }

    #[test]
    fn a_case_variant_prefix_with_a_missing_leaf_is_stale() {
        let vault = scratch_vault("case-variant-missing-leaf");
        fs::create_dir_all(vault.root.join("Guides")).unwrap();
        let yaml = block(&[("guides/README.md", "raw")]);
        let checked = check(&vault, &yaml);
        assert!(checked.loaded(), "{:?}", checked.fatals);
        assert_eq!(checked.findings.len(), 1, "{:?}", checked.findings);
        let finding = &checked.findings[0];
        assert_eq!(finding.rule, "MANAGED-STALE");
        assert_eq!(finding.repair, ManagedPathRepair::RemoveEntry);
        let rendered = finding.to_string();
        assert!(rendered.contains("guides/README.md"), "{rendered}");
        assert!(rendered.contains("raw"), "{rendered}");
        assert!(
            !rendered.contains("Guides/README.md"),
            "a variant path that does not exist is not offered: {rendered}"
        );
    }

    #[test]
    fn report_only_findings_carry_no_repair() {
        let vault = scratch_vault("report-only-repair");
        write(
            vault.root.as_path(),
            "README.md",
            "---\ntype: \"raw\"\ntitle: \"Readme\"\n---\n\n# Readme\n",
        );
        let checked = check(&vault, &block(&[("README.md", "raw")]));
        let frontmatter = checked
            .findings
            .iter()
            .find(|finding| finding.rule == "MANAGED-FRONTMATTER")
            .expect("the frontmatter finding fires");
        assert_eq!(frontmatter.repair, ManagedPathRepair::None);

        let vault = scratch_vault("report-only-dir-repair");
        fs::create_dir_all(vault.root.join("guides.md")).unwrap();
        let checked = check(&vault, &block(&[("guides.md", "raw")]));
        assert_eq!(checked.findings[0].rule, "MANAGED-DIRECTORY");
        assert_eq!(checked.findings[0].repair, ManagedPathRepair::None);

        let vault = scratch_vault("report-only-ancestor-repair");
        write(vault.root.as_path(), "README.md", "# Readme\n");
        let checked = check(&vault, &block(&[("README.md/nested.md", "raw")]));
        assert_eq!(checked.findings[0].rule, "MANAGED-ANCESTOR");
        assert_eq!(checked.findings[0].repair, ManagedPathRepair::None);
    }
}
