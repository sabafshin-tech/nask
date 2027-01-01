// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Linting: markdown validity via rumdl (markdownlint `MD0xx`
//! rules), embedded block validation ([`crate::lint_block`]), and
//! nask-native checks (frontmatter schema, wikilink targets,
//! issue layout/type/subtask invariants, supersedes/related-issues and
//! dependency-edge frontmatter consistency, ADR identity, and
//! `<details>`-block structure).
//!
//! # rumdl integration (library crate, not CLI)
//!
//! `rumdl_lib` (the `rumdl` crate, pinned exactly in `Cargo.toml` and kept
//! in lockstep with the mise-pinned CLI in `mise.toml`) is linked with
//! `default-features = false` so the heavy native stack (tokio,
//! tower-lsp, notify) is excluded; MSRV 1.94 is below nask's 1.97. The
//! public lint surface is [`MarkdownRules`] +
//! [`lint_markdown`] / [`lint_markdown_scoped`]: rules are
//! built via `rumdl::rules::all_rules` + `filter_rules`, and each rule's
//! `check` runs against a `LintContext` built from the document text.
//! The fix surface [`fix_markdown`] / [`fix_markdown_scoped`] runs the
//! same rules plus the selected native normalisations; under managed
//! span ownership it masks the `## Comments` span (keeping allowed
//! managed fold wrapper lines visible), applies the fixes to the rest of
//! the document, and splices the original span bytes back verbatim. A
//! span that cannot be relocated is a loud [`LintError::Fix`].
//!
//! A vault-root `.rumdl.toml` is honored for the `[global]` rule lists
//! (enable / disable / extend-disable / extend-enable, "all" keyword
//! included), the `[MD060]` per-rule section (enabled / style /
//! aligned-delimiter), and the `exclude` globs (see
//! [`vault_exclude_matchers`] / [`path_is_excluded`]) via
//! [`parse_rumdl_config`]; rumdl's own config *file* loader is private,
//! so only those keys are parsed here. The `exclude` globs gate the
//! MARKDOWN RULES only: [`lint_file`] still runs the nask-native checks
//! and embedded-block validation on an excluded file, so an excluded
//! subtree (the research tree) stays visible to `nask lint` for vault
//! hygiene. Other per-rule options and
//! `respect-gitignore` are not honored by `nask lint` v1 — documented
//! in the CLI help.
//!
//! MD060 (table format) is opt-in in rumdl's registry and nask enables
//! it by default with the curated `compact` style — the shape nask's
//! table writer emits. The vault `.rumdl.toml` overrides
//! both the inclusion (rule lists) and the rule's config (`[MD060]`
//! section).
//!
//! The other opt-in rules rumdl's registry excludes from its default set
//! are curated default-on too: MD070 (nested fence
//! collision), MD073 (hand-written `<!-- toc -->` validation), MD080
//! (heading-anchor collisions), MD083 (mojibake), MD084 (invisible
//! characters), MD085 (paragraph continuation indent), and MD088
//! (look-alike Unicode quotes; landed in rumdl 0.2.51). The vault `.rumdl.toml`
//! rule lists stay authoritative over them — `lists_exclude_rule`
//! prevents the curated default from re-adding a rule the lists
//! explicitly exclude.

use std::path::{Path, PathBuf};

use rumdl_lib::config::{Config, GlobalConfig, MarkdownFlavor};
use rumdl_lib::lint_context::LintContext;
use rumdl_lib::rule::Rule;
use rumdl_lib::rules::{
    MD013Config, MD060Config, MD060TableFormat, MD070NestedCodeFence, MD073TocValidation,
    MD080HeadingAnchorCollision, MD083DetectMojibake, MD084InvisibleCharacters,
    MD085ParagraphContinuationIndent, MD088QuotesDashes, all_rules, filter_rules,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use thiserror::Error;

pub use crate::lint_block::{
    BlockDiagnostic, BlockFinding, BlockParserMode, validate_blocks, validate_blocks_in_mode,
};

use crate::config::PlacementTable;
use crate::conformance::{self, ConformanceConfig};
use crate::doc_sections::{DocSectionsConfig, Section};
use crate::edit_ops::SpanOwnership;
use crate::graph::{Graph, is_external_url, normalize_target};
use crate::parse::{Document, extract_markdown_links, extract_wikilinks};
use crate::schema;
use crate::vault::Vault;
use crate::workflow::TypeMachine;
use crate::{issue, subtask};

/// Severity of a lint finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Severity {
    /// The finding breaks rendering or validity (markdown rule errors,
    /// block failures, schema/hash violations).
    Error,
    /// The finding is advisory (markdown rule warnings).
    Warning,
}

/// One lint finding with a position and a rendering-impact message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    /// The rule that fired: an `MD0xx` markdownlint id, or a nask-native
    /// rule name (`SCHEMA`, `SECTIONS`, `FRONTMATTER`, `WIKILINK`,
    /// `AMBIGUOUS-WIKILINK`, `VALUE`, `LAYOUT`, `TYPE`, `SUBTASKS`,
    /// `PARSE`, `BLOCK`, `TABLE-SEPARATOR`).
    pub rule: String,
    /// Severity of the finding.
    pub severity: Severity,
    /// 1-based line; `0` when the finding covers the whole document
    /// (e.g. a frontmatter parse error).
    pub line: usize,
    /// 1-based column; `0` when the finding covers the whole line.
    pub column: usize,
    /// What is wrong and — where relevant — how it affects rendering.
    pub message: String,
}

/// Per-file lint report: markdown findings plus embedded-block results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileReport {
    /// The file, as the caller displays it (usually vault-relative).
    pub path: String,
    /// Markdown + nask-native findings, sorted by (line, column, rule).
    pub findings: Vec<Finding>,
    /// Embedded block validation results (render-as-markdown languages
    /// only). Blocks are reported whether they pass or fail, so agents
    /// see the full picture.
    pub blocks: Vec<BlockFinding>,
}

impl FileReport {
    /// Whether the file is fully clean (no findings, no failing blocks).
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty() && self.blocks.iter().all(|block| block.pass)
    }

    /// The number of failing blocks in this file.
    #[must_use]
    pub fn failing_blocks(&self) -> usize {
        self.blocks.iter().filter(|block| !block.pass).count()
    }
}

/// Rules disabled by default (`nask lint` without a vault `.rumdl.toml`).
/// These are the rules that genuinely conflict with nask's canonical
/// document format — the six that remain once the curated default-ons
/// enabled everything else:
///
/// - MD012: an empty `## Description` renders three consecutive blank
///   lines in the canonical issue format.
/// - MD013: the org-wide standing line-length disable (URLs, tables, and
///   code samples exceed any reasonable limit).
/// - MD025: the frontmatter `title:` counts as an implicit H1, so nask's
///   canonical `# {{ title }}` body heading always "duplicates" it.
/// - MD033: nask's canonical `<details>`/`<summary>` blocks are inline
///   HTML; the native DETAILS rule validates their structure instead.
/// - MD072: nask's canonical output writes `type` before `title` —
///   intentional.
/// - MD082: nask template skeletons are `# Title` followed directly by
///   `## Section` headings; the "no content before the next heading"
///   warning is noise for structurally-heading-only docs.
///
/// Everything else rumdl ships default-on runs, including MD031/032
/// (blank lines around fences and
/// lists), MD034 (bare URLs), MD040 (fenced-code language), and MD058
/// (blank lines around tables) — the canonical writer emits all of these
/// clean, so they fire on hand-edited violations. MD024 is absent
/// too: rumdl's duplicate-heading rule runs with its default
/// `siblings-only` semantics — same-parent duplicates are flagged, while
/// the same text at a different level or under a different parent (e.g.
/// `### Added` in every changelog release) is allowed.
///
/// Opt-in rules (absent from rumdl's default set) are curated default-on
/// via `apply_curated_optins`; they are not listed here, and a vault
/// `.rumdl.toml` rule list remains authoritative over them:
///
/// - MD060 (table format, `compact` style — the shape the table writer
///   emits), MD070 (nested fence collision), MD073 (validates
///   hand-written `<!-- toc -->` blocks; nask's auto TOC is marker-free,
///   so tool output is inert), MD080 (heading-anchor collisions at
///   H1/H2 — `levels = [1, 2]`, so the canonical repeatable `###`
///   subsections never collide), MD083 (mojibake), MD084 (invisible
///   characters), MD085 (paragraph continuation indent), MD088
///   (look-alike Unicode quotes; landed in rumdl 0.2.51).
/// - MD063 (heading capitalization) and MD087 (unused disable comments)
///   stay off: MD063 would enforce a case style on arbitrary
///   user-authored headings, and MD087's findings arrive through a
///   suppression-report path `nask lint` never invokes (its `check()` is
///   a no-op in-process).
///
/// MD001 (heading increment), MD014 (commands show output), and MD064
/// (multiple consecutive spaces) are rumdl default-on rules nask never
/// disabled; MD071 is absent because the canonical format emits exactly
/// one blank line after the frontmatter fence.
pub const NASK_DEFAULT_DISABLE: &[&str] = &["MD012", "MD013", "MD025", "MD033", "MD072", "MD082"];

/// Every nask-native rule id `nask lint` reports, sorted. The served
/// lint reference names each one and the vocabulary gate binds the page
/// to this constant, so a new native rule cannot land undocumented.
///
/// The ids are the report vocabulary, not configuration keys: the
/// configurable conformance rules (`sections`, `frontmatter`,
/// `supersede_*`, ...) live in the config registry and are documented
/// on the conformance configuration page.
pub const NATIVE_RULE_IDS: &[&str] = &[
    "ADR-IDENTITY",
    "AMBIGUOUS-WIKILINK",
    "ARCHIVE",
    "BLOCKED-CYCLE",
    "BLOCKED-ORPHAN",
    "BLOCKED-SELF",
    "COMMENTS",
    "DETAILS",
    "HIERARCHY",
    "HISTORY",
    "LAYOUT",
    "MARKDOWN-LINK",
    "MISSING-PROJECT",
    "PARSE",
    "PLACEMENT",
    "RELATED",
    "RELISSUE",
    "RELTARGET",
    "SCHEMA",
    "SELF-LINK",
    "SLUG-MISMATCH",
    "SUBTASKS",
    "SUPERSEDE-ADR",
    "SUPERSEDE-CYCLE",
    "SUPERSEDE-ORPHAN",
    "SUPERSEDE-SELF",
    "SUPERSEDE-SYMMETRY",
    "TABLE-SEPARATOR",
    "TYPE",
    "UNKNOWN-PROJECT",
    "VALUE",
    "WIKILINK",
];

/// The pinned `rumdl` library version, derived from the workspace lock
/// at build time (`build.rs`) — the served lint catalogue's provenance
/// stamp, never hand-typed.
pub const RUMDL_VERSION: &str = env!("NASK_RUMDL_VERSION");

/// The full rumdl rule catalogue, rendered from the pinned library:
/// code, alias, one-line meaning, category, fixability, the library's
/// default state, and each rule's user-facing config defaults. The
/// served lint reference embeds it, and the freshness gate regenerates
/// the wiki mirror byte-for-byte.
///
/// `config_schema()` is deliberately never consulted: its NUL sentinels
/// exist for validation only and must never reach output.
#[must_use]
pub fn rumdl_catalogue() -> String {
    use std::fmt::Write as _;

    let config = Config::default();
    let rules = all_rules(&config);
    let opt_in = rumdl_lib::rules::opt_in_rules();
    let mut out = String::new();
    out.push_str("## Rule catalogue\n\n");
    let _ = writeln!(
        out,
        "Rendered from the pinned `rumdl` library, version `{RUMDL_VERSION}`.\n"
    );
    let _ = writeln!(
        out,
        "| Rule | Alias | Meaning | Category | Fix | Library default | Config defaults |"
    );
    let _ = writeln!(out, "| --- | --- | --- | --- | --- | --- | --- |");
    for rule in &rules {
        let name = rule.name();
        let alias = rumdl_lib::config::primary_alias(name).unwrap_or("-");
        let defaults = rule.default_config_section().map_or_else(
            || "-".to_string(),
            |(_, value)| {
                let rendered = toml_inline(&value);
                if rendered.trim().is_empty() {
                    "-".to_string()
                } else {
                    rendered
                }
            },
        );
        let default_state = if opt_in.contains(name) {
            "opt-in"
        } else {
            "on"
        };
        let _ = writeln!(
            out,
            "| [{name}](https://rumdl.dev/{}/) | `{alias}` | {} | {} | {} | {default_state} | {} |",
            name.to_lowercase(),
            cell(rule.description()),
            category_name(rule.category()),
            fix_name(rule.fix_capability()),
            cell(&defaults),
        );
    }
    out
}

/// A table cell: pipes escaped and newlines flattened so an upstream
/// description can never break the row structure.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// The lower-case category name for the catalogue table.
const fn category_name(category: rumdl_lib::rule::RuleCategory) -> &'static str {
    use rumdl_lib::rule::RuleCategory;
    match category {
        RuleCategory::Heading => "heading",
        RuleCategory::List => "list",
        RuleCategory::CodeBlock => "code block",
        RuleCategory::Link => "link",
        RuleCategory::Image => "image",
        RuleCategory::Html => "html",
        RuleCategory::Emphasis => "emphasis",
        RuleCategory::Whitespace => "whitespace",
        RuleCategory::Blockquote => "blockquote",
        RuleCategory::Table => "table",
        RuleCategory::FrontMatter => "frontmatter",
        RuleCategory::Other => "other",
    }
}

/// The fixability wording for the catalogue table.
const fn fix_name(capability: rumdl_lib::rule::FixCapability) -> &'static str {
    use rumdl_lib::rule::FixCapability;
    match capability {
        FixCapability::FullyFixable => "fully fixable",
        FixCapability::ConditionallyFixable => "conditionally fixable",
        FixCapability::Unfixable => "unfixable",
    }
}

/// One TOML config value rendered inline (tables as `key = value` pairs)
/// for the catalogue's config-defaults cell.
fn toml_inline(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => format!("\"{text}\""),
        toml::Value::Table(table) => table
            .iter()
            .map(|(key, value)| format!("{key} = {}", toml_inline(value)))
            .collect::<Vec<_>>()
            .join("; "),
        other => other.to_string(),
    }
}

/// The active markdown rule set (rumdl), with the vault's `[global]`
/// rule lists and `[MD060]` section applied (see
/// [`Self::from_rumdl_config`]). Built once per lint run.
pub struct MarkdownRules {
    rules: Vec<Box<dyn Rule>>,
    flavor: MarkdownFlavor,
}

impl Default for MarkdownRules {
    fn default() -> Self {
        Self::with_disabled(NASK_DEFAULT_DISABLE)
    }
}

impl MarkdownRules {
    /// All default rules, minus the given rule ids (markdownlint IDs like
    /// `MD001`, or aliases).
    #[must_use]
    pub fn with_disabled(disabled: &[&str]) -> Self {
        let global = GlobalConfig {
            disable: disabled.iter().map(|s| (*s).to_string()).collect(),
            ..Default::default()
        };
        Self::from_global_config(&global)
    }

    /// Build the rule set from a [`GlobalConfig`] (typically parsed from a
    /// vault `.rumdl.toml` `[global]` section). MD060 gets the curated
    /// compact config unless a `[MD060]` section is supplied — see
    /// [`Self::from_rumdl_config`].
    #[must_use]
    pub fn from_global_config(global: &GlobalConfig) -> Self {
        Self::from_rumdl_config(&RumdlConfig {
            global: global.clone(),
            md060: None,
        })
    }

    /// Build the rule set from the vault `.rumdl.toml` surface: the
    /// `[global]` rule lists (rumdl `filter_rules` semantics, the "all"
    /// keyword included) plus the `[MD060]` per-rule section.
    ///
    /// MD060 is opt-in in rumdl's registry; nask's curated default makes
    /// it default-on with `compact` style and `aligned-delimiter = false`
    /// — the shape nask's table writer emits. A vault config
    /// overrides that default: `[global]` rule lists decide inclusion
    /// exactly as they do for any other rule (an explicit `enable` set
    /// without MD060 excludes it; `disable` / `extend-disable` turn it
    /// off), and the `[MD060]` section overrides the rule's config
    /// (`enabled = false` turns it off authoritatively — it wins over an
    /// explicit `[global]` enable; `style = "any"` relaxes the format
    /// check to detect-and-preserve).
    #[must_use]
    pub fn from_rumdl_config(config: &RumdlConfig) -> Self {
        let base = filter_rules(&all_rules(&Config::default()), &config.global);
        Self {
            rules: apply_curated_optins(base, config),
            flavor: config.global.flavor,
        }
    }
}

/// The `.rumdl.toml` surface `nask lint` honors: the `[global]` rule
/// lists plus per-rule sections. v1 parses only `[MD060]`; any other
/// per-rule section is ignored.
#[derive(Debug, Clone, Default)]
pub struct RumdlConfig {
    /// The `[global]` section (rule lists + flavor).
    pub global: GlobalConfig,
    /// The `[MD060]` section, when present — overrides the curated
    /// compact default for the MD060 table-format rule.
    pub md060: Option<Md060Section>,
}

/// The `[MD060]` section surface honored by `nask lint` v1. Missing keys
/// default to nask's curated compact values, so a section that sets only
/// `style` keeps the rest of the curated config (rumdl's own defaults
/// would reset `style` to "any"). Unknown keys are ignored, like the
/// rest of the v1 config surface.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Md060Section {
    /// `false` turns MD060 off authoritatively: the rule is excluded
    /// even when `[global]` lists explicitly include it (MD060's
    /// `check()` never consults `enabled` — the flag is load-time only —
    /// so disable beats enable, mirroring rumdl's
    /// `apply_per_rule_enabled`).
    pub enabled: bool,
    /// rumdl MD060 style: `compact` (nask canonical), `aligned`,
    /// `aligned-no-space`, `tight`, or `any` (detect and preserve).
    pub style: String,
    /// rumdl's `aligned-delimiter`: pads delimiter dashes to header text
    /// width under compact/tight. nask keeps it `false` so the
    /// TABLE-SEPARATOR rule owns dash counts.
    #[serde(rename = "aligned-delimiter", alias = "aligned_delimiter")]
    pub aligned_delimiter: bool,
}

impl Default for Md060Section {
    fn default() -> Self {
        Self {
            enabled: true,
            style: "compact".to_string(),
            aligned_delimiter: false,
        }
    }
}

/// Parse the `.rumdl.toml` surface nask honors: the `[global]` rule
/// lists (and flavor) plus the `[MD060]` per-rule section. Unknown keys
/// and unknown per-rule sections are ignored — rumdl's full config
/// surface is not honored by `nask lint` v1.
///
/// # Errors
///
/// [`toml::de::Error`] when the text is not valid TOML or a parsed
/// section has a wrong-typed value (e.g. `[MD060] style = 42`).
pub fn parse_rumdl_config(toml_text: &str) -> Result<RumdlConfig, toml::de::Error> {
    #[derive(Deserialize, Default)]
    struct RumdlToml {
        #[serde(default)]
        global: Option<GlobalConfig>,
        #[serde(default, rename = "MD060")]
        md060: Option<Md060Section>,
    }
    let parsed: RumdlToml = toml::from_str(toml_text)?;
    Ok(RumdlConfig {
        global: parsed.global.unwrap_or_default(),
        md060: parsed.md060,
    })
}

/// Build the active MD060 rule with the curated compact config, merging
/// the vault's `[MD060]` section over it. Mirrors rumdl's own
/// construction (`MD013Config::default()`; nask does not parse `[MD013]`
/// sections in v1).
fn curated_md060(section: Option<&Md060Section>, md013_disabled: bool) -> Box<dyn Rule> {
    let section = section.cloned().unwrap_or_default();
    let config = MD060Config {
        enabled: section.enabled,
        style: section.style,
        aligned_delimiter: section.aligned_delimiter,
        ..MD060Config::default()
    };
    Box::new(MD060TableFormat::from_config_struct(
        config,
        MD013Config::default(),
        md013_disabled,
    ))
}

/// Whether MD013 is excluded from the rule set — mirrors rumdl's
/// `from_config` (MD060 inherits MD013's line length only when MD013
/// runs; under compact the max-width path is inert anyway).
fn md013_disabled(global: &GlobalConfig) -> bool {
    let mut lists = global.disable.iter().chain(&global.extend_disable);
    lists.any(|rule| rule == "MD013" || rule.eq_ignore_ascii_case("all"))
}

/// Whether the vault's `[global]` lists explicitly exclude `rule_id` from
/// the set `filter_rules` produced — the cases where nask's curated
/// default must not re-add it: a `disable`/`extend-disable` mention, or
/// an explicit `enable` set (non-empty) that does not mention it.
fn lists_exclude_rule(global: &GlobalConfig, rule_id: &str) -> bool {
    let mentions = |list: &[String]| {
        list.iter()
            .any(|rule| rule == rule_id || rule.eq_ignore_ascii_case("all"))
    };
    if mentions(&global.disable) || mentions(&global.extend_disable) {
        return true;
    }
    if !global.enable.is_empty() || global.enable_is_explicit {
        return !(mentions(&global.enable) || mentions(&global.extend_enable));
    }
    false
}

/// The opt-in rules nask curates default-on, built with their curated
/// configs. They are absent from rumdl's default set — the
/// registry's `enabled` load-time flag never runs inside nask, so
/// inclusion is decided here, and each instance carries the config that
/// matches nask's canonical format. MD060 is handled separately (it has
/// a vault-overridable `[MD060]` section).
/// The curated MD080 instance: heading-anchor collisions at H1/H2 only
/// (`levels = [1, 2]`). The canonical changelog repeats `### Added` under
/// every release and docs nest `###` subsections under different `##`
/// parents — same-slug H3s are by design (MD024's siblings-only already
/// allows them), so checking them would flag tool output. rumdl does not
/// re-export `MD080Config`, so the rule is built through its public
/// `from_config` path with a `[MD080]`-shaped section, mirroring what a
/// vault config would supply (nask's toml 0.9 deserializes rumdl's
/// config types fine — `toml::Value` is self-describing). The parse
/// cannot fail: the string is a constant in this module.
fn curated_md080() -> Box<dyn Rule> {
    #[expect(
        clippy::expect_used,
        reason = "the curated [MD080] section is a static constant in this module; the parse cannot fail"
    )]
    let config: Config = toml::from_str("[MD080]\nlevels = [1, 2]\n")
        .expect("the curated [MD080] section is static, valid TOML");
    MD080HeadingAnchorCollision::from_config(&config)
}

/// The opt-in rules nask curates default-on, built with their curated
/// configs. They are absent from rumdl's default set — the
/// registry's `enabled` load-time flag never runs inside nask, so
/// inclusion is decided here, and each instance carries the config that
/// matches nask's canonical format. MD060 is handled separately (it has
/// a vault-overridable `[MD060]` section).
fn curated_optin_rules() -> Vec<Box<dyn Rule>> {
    vec![
        Box::new(MD070NestedCodeFence::new()),
        Box::new(MD073TocValidation::new()),
        curated_md080(),
        Box::new(MD083DetectMojibake::default()),
        Box::new(MD084InvisibleCharacters::default()),
        Box::new(MD085ParagraphContinuationIndent::new()),
        Box::new(MD088QuotesDashes::default()),
    ]
}

/// Apply nask's curated opt-in policy to the `filter_rules` output.
///
/// The opt-in rules are absent from rumdl's default set, so the filtered
/// set contains each only when the vault lists include it. MD060's
/// `[MD060] enabled = false` is authoritative: the rule is dropped even
/// when the filtered set contains it (MD060's `check()` never consults
/// `enabled` — the flag is load-time only). Otherwise, when a curated
/// rule is present the registry-built instance is replaced with the
/// curated config; when it is absent, the curated default adds it back —
/// unless the vault's lists explicitly excluded it.
fn apply_curated_optins(mut rules: Vec<Box<dyn Rule>>, config: &RumdlConfig) -> Vec<Box<dyn Rule>> {
    // `[MD060] enabled = false` is authoritative for MD060: MD060's
    // `check()` never consults `config.enabled` (the flag is load-time
    // only), so a disabled rule must be dropped from the set even when
    // `[global]` lists explicitly include it — disable beats enable,
    // mirroring rumdl's `apply_per_rule_enabled`. The curated default
    // must not re-add it below.
    if config
        .md060
        .as_ref()
        .is_some_and(|section| !section.enabled)
    {
        rules.retain(|rule| rule.name() != "MD060");
    } else {
        let in_set = rules.iter().any(|rule| rule.name() == "MD060");
        if in_set {
            for rule in &mut rules {
                if rule.name() == "MD060" {
                    *rule = curated_md060(config.md060.as_ref(), md013_disabled(&config.global));
                }
            }
        } else if !lists_exclude_rule(&config.global, "MD060") {
            rules.push(curated_md060(
                config.md060.as_ref(),
                md013_disabled(&config.global),
            ));
        }
    }
    // The remaining curated opt-ins have no per-rule sections in v1:
    // present -> replace with the curated instance, absent -> add back
    // unless the vault lists excluded it.
    for curated in curated_optin_rules() {
        let rule_id = curated.name();
        match rules.iter().position(|rule| rule.name() == rule_id) {
            Some(index) => rules[index] = curated,
            None if !lists_exclude_rule(&config.global, rule_id) => rules.push(curated),
            None => {}
        }
    }
    rules
}

/// Parse the `[global]` section of a `.rumdl.toml` (rule lists and
/// flavor) — the `[global]`-only view of [`parse_rumdl_config`]. Unknown
/// keys and per-rule sections are ignored — rumdl's full config surface
/// is not honored by `nask lint` v1.
///
/// # Errors
///
/// [`toml::de::Error`] when the text is not valid TOML or `global` is not
/// a table.
pub fn parse_rumdl_global(toml_text: &str) -> Result<GlobalConfig, toml::de::Error> {
    parse_rumdl_config(toml_text).map(|config| config.global)
}

/// Load the rule set for a vault: the vault-root `.rumdl.toml` `[global]`
/// section when present, else the curated [`NASK_DEFAULT_DISABLE`] set.
/// A malformed `.rumdl.toml` falls back to the curated defaults (the CLI
/// reports the config problem separately). A configured vault is
/// authoritative — it replaces the nask defaults, mirroring rumdl's own
/// config semantics.
#[must_use]
pub fn vault_markdown_rules(vault: &Vault) -> MarkdownRules {
    let config_path = vault.root.join(".rumdl.toml");
    match std::fs::read_to_string(config_path) {
        Ok(text) => parse_rumdl_config(&text)
            .map_or_default(|config| MarkdownRules::from_rumdl_config(&config)),
        Err(_) => MarkdownRules::default(),
    }
}

/// The compiled `exclude` glob matchers from the vault-root `.rumdl.toml`
/// `[global]` section: the same [`rumdl_lib::discovery::ExcludeMatchers`]
/// the rumdl CLI builds, so the glob dialect is pin-exact (globset,
/// vault-relative patterns, directory-pattern expansion). Empty when the
/// vault has no `.rumdl.toml`, no `exclude` list, or an unparseable
/// config (the CLI reports config problems separately).
#[must_use]
pub fn vault_exclude_matchers(vault: &Vault) -> rumdl_lib::discovery::ExcludeMatchers {
    let config_path = vault.root.join(".rumdl.toml");
    let exclude = match std::fs::read_to_string(config_path) {
        Ok(text) => parse_rumdl_global(&text).map_or_default(|global| global.exclude),
        Err(_) => Vec::new(),
    };
    rumdl_lib::discovery::ExcludeMatchers::new(&exclude)
}

/// Is `path` excluded by the vault's `.rumdl.toml` `exclude` globs?
///
/// Mirrors rumdl's own walk decision: the path is matched in
/// its vault-root-relative form first (patterns are project-root
/// relative), then — for absolute patterns — in its canonical absolute
/// form. The [`rumdl_lib::discovery::ExcludeMatchers`] type owns the
/// globset dialect, so this never drifts from the prek hook's `rumdl
/// check`. [`lint_file`] consults it to gate the RUMDL MARKDOWN RULES
/// only: nask-native checks run on excluded files too.
#[must_use]
pub fn path_is_excluded(
    matchers: &rumdl_lib::discovery::ExcludeMatchers,
    vault: &Vault,
    path: &Path,
) -> bool {
    let relative = rumdl_lib::discovery::path_relative_to(path, &vault.root);
    matchers.excludes_file(relative.as_deref(), path)
}

/// Mask the comments span of `text`: the span content **below its
/// `## Comments` heading line** is replaced with nothing but its
/// newlines, so markdown rules evaluate the tool-owned thread as blank
/// lines and every line number outside the span stays exactly in place
/// (the newline count is untouched). `None` when the text carries no
/// comments span, or carries one with no content below the heading.
///
/// The heading line itself stays declared: the section map, the TOC and
/// the auto-TOC's `[Comments](#comments)` entry all serve it as one
/// structural leaf, so anchor rules (MD051) must still resolve it. The
/// span is never markdown structure: heading lines, duplicates, and
/// fences inside comment bodies are legal hazard content and must not
/// produce findings; the `COMMENTS` lint rule is the authority inside the
/// span. Blank lines (rather than space-filled lines) are the mask shape
/// because a line of spaces is itself a markdownlint finding (MD009
/// trailing spaces); MD012's multiple-blank-lines rule is off in the
/// curated default set.
///
/// The mask is scoped to span ownership: a kind that owns no managed
/// span ([`SpanOwnership::Unowned`], plain Markdown) carries no
/// tool-owned thread, so a user `## Comments` heading there is ordinary
/// content that stays unmasked.
fn mask_comments_span(text: &str, span: SpanOwnership) -> Option<String> {
    masked_comments_span(text, span, false)
}

/// The masked fix input of one document: the same span mask the lint
/// surface uses, with the managed fold's own wrapper lines inside the
/// span left visible so the masked document stays balanced HTML for the
/// fix engine.
fn mask_comments_span_for_fix(text: &str, span: SpanOwnership) -> Option<String> {
    masked_comments_span(text, span, true)
}

/// The shared comments-span mask. `preserve_wrappers` keeps the owned
/// fold wrapper lines that fall inside the span visible; every other
/// non-newline byte below the heading is removed.
fn masked_comments_span(
    text: &str,
    span: SpanOwnership,
    preserve_wrappers: bool,
) -> Option<String> {
    if span == SpanOwnership::Unowned {
        return None;
    }
    let (start, end) = crate::comment::comments_span(text)?;
    let content_start = text[start..end]
        .find('\n')
        .map_or(end, |offset| start + offset + 1);
    if content_start >= end {
        return None;
    }
    let mut wrappers: Vec<std::ops::Range<usize>> = if preserve_wrappers {
        crate::fold::managed_wrapper_ranges(text, (start, end), None)
            .into_iter()
            .filter_map(|(lo, hi)| {
                let lo = lo.max(content_start);
                let hi = hi.min(end);
                (lo < hi).then_some(lo..hi)
            })
            .collect()
    } else {
        Vec::new()
    };
    wrappers.sort_by_key(|range| range.start);
    let mut masked = String::with_capacity(text.len());
    masked.push_str(&text[..content_start]);
    let mut cursor = content_start;
    for wrapper in wrappers {
        if wrapper.end <= cursor {
            continue;
        }
        let keep_start = wrapper.start.max(cursor);
        if keep_start > cursor {
            mask_span_bytes(&mut masked, &text[cursor..keep_start]);
        }
        let keep_end = wrapper.end.min(end);
        masked.push_str(&text[keep_start..keep_end]);
        cursor = keep_end;
    }
    if cursor < end {
        mask_span_bytes(&mut masked, &text[cursor..end]);
    }
    masked.push_str(&text[end..]);
    Some(masked)
}

/// Append only the newline bytes of a masked span chunk.
fn mask_span_bytes(out: &mut String, chunk: &str) {
    for byte in chunk.bytes() {
        if matches!(byte, b'\n' | b'\r') {
            out.push(char::from(byte));
        }
    }
}

/// Run the markdown rules over a document's text, with the managed
/// comments span's content masked first (see `mask_comments_span`): the
/// span is a tool-owned comment thread, never markdown structure, and
/// line numbers elsewhere do not move under the mask. This is the
/// managed scope (docs, live issues, archived records); a target kind
/// that owns no managed span lints through [`lint_markdown_scoped`] with
/// [`SpanOwnership::Unowned`] instead.
#[must_use]
pub fn lint_markdown(text: &str, rules: &MarkdownRules) -> Vec<Finding> {
    lint_markdown_scoped(text, rules, SpanOwnership::Managed)
}

/// Run the markdown rules under a target's span ownership. Only a managed
/// span masks: a plain-Markdown target owns no managed content, so its
/// user `## Comments` heading is ordinary text and a finding introduced
/// under it stays visible to the write gate.
#[must_use]
pub fn lint_markdown_scoped(
    text: &str,
    rules: &MarkdownRules,
    span: SpanOwnership,
) -> Vec<Finding> {
    let masked = mask_comments_span(text, span);
    let ctx = LintContext::new(masked.as_deref().unwrap_or(text), rules.flavor, None);
    let mut findings = Vec::new();
    for rule in &rules.rules {
        if rule.should_skip(&ctx) {
            continue;
        }
        // A rule error (e.g. a workspace-index rule run single-file) is
        // skipped, never fatal: the remaining rules still report.
        if let Ok(warnings) = rule.check(&ctx) {
            // Apply the SAME inline-config gate the fix
            // engine applies (`filter_warnings_by_inline_config`, the
            // fix coordinator's filter), so `<!-- rumdl-disable -->` /
            // `-next-line` / disable-enable blocks suppress lint
            // findings exactly as they suppress fixes — lint never
            // reports a finding the repair surface will not fix.
            let warnings = rumdl_lib::utils::fix_utils::filter_warnings_by_inline_config(
                warnings,
                ctx.inline_config(),
                rule.name(),
            );
            for warning in warnings {
                findings.push(Finding {
                    rule: warning
                        .rule_name
                        .clone()
                        .unwrap_or_else(|| rule.name().to_string()),
                    severity: match warning.severity {
                        rumdl_lib::rule::Severity::Error => Severity::Error,
                        rumdl_lib::rule::Severity::Warning | rumdl_lib::rule::Severity::Info => {
                            Severity::Warning
                        }
                    },
                    line: warning.line,
                    column: warning.column,
                    message: warning.message,
                });
            }
        }
    }
    findings.sort_by(|a, b| {
        (a.line, a.column, &a.rule, &a.message).cmp(&(b.line, b.column, &b.rule, &b.message))
    });
    findings
}

/// The outcome of one rumdl fix pass over a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixPass {
    /// The fixed text in the document's own line-ending convention
    /// (byte-identical to the input when nothing changed).
    pub text: String,
    /// Whether the pass changed any byte.
    pub changed: bool,
    /// The rules that applied a fix, sorted.
    pub fixed_rules: Vec<String>,
    /// Iterations the fix loop ran.
    pub iterations: usize,
    /// Whether the loop converged (content stabilized).
    pub converged: bool,
    /// The rules in an oscillation cycle (empty unless non-convergence).
    pub conflicting_rules: Vec<String>,
    /// The ordered cycle sequence (empty unless non-convergence).
    pub conflict_cycle: Vec<String>,
}

/// The native-fix scope of one target: which nask-native N1
/// normalisations the fix pass may apply. Native fixes are the engine's
/// own — not rumdl's — and respect the same dispatch discipline as the
/// rumdl rules: a restricted fix pass (a `rules` allowlist) changes
/// nothing beyond the allowlist, and a native rule that is switched off
/// does not fix.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeFixScope {
    /// Apply the TABLE-SEPARATOR clamp: every GFM delimiter cell with
    /// more than three hyphens is normalised to exactly `---` (alignment
    /// colons preserved), the canonical delimiter form the native
    /// rule's wording specifies. Set when the rule is enabled and the
    /// fix pass is unrestricted.
    pub table_separator: bool,
    /// Apply the canonical EOF shape: exactly one trailing newline in
    /// the text's own line-ending convention, trailing whitespace and
    /// blank lines collapsed. Plain markdown only — docs and issues
    /// normalise their EOF through their own writers — and only when
    /// the fix pass is unrestricted.
    pub eof: bool,
}

/// A requested fix-rule id that names no active markdown rule.
#[derive(Debug, Error)]
#[error("unknown rule id {id:?}: not an active markdown rule for this vault")]
pub struct UnknownRule {
    /// The id exactly as the caller supplied it.
    pub id: String,
}

/// The fix iteration cap handed to the engine. The engine caps itself at
/// the same ceiling, so the loop always terminates.
const FIX_MAX_ITERATIONS: usize = 100;

/// Apply the fix engine to one managed document: the [`SpanOwnership::Managed`]
/// delegate of [`fix_markdown_scoped`].
///
/// # Errors
///
/// [`LintError::Fix`] when the engine fails on the document or the
/// managed comments span cannot be relocated after the fix passes.
pub fn fix_markdown(
    text: &str,
    rules: &MarkdownRules,
    config: &rumdl_lib::config::Config,
    config_path: Option<&Path>,
    native: NativeFixScope,
) -> Result<FixPass, LintError> {
    fix_markdown_scoped(
        text,
        rules,
        config,
        config_path,
        native,
        SpanOwnership::Managed,
    )
}

/// Apply the fix engine to one document under a target's span ownership:
/// the rumdl pass (LF-normalized fixes with the document's line-ending
/// convention restored, `config_path` set — the per-file configuration
/// identity — and `source_file` unset so filesystem-aware rules stay
/// inert, the same no-source-file context [`lint_markdown_scoped`] lints
/// under, so lint and fix scope cannot drift), then the nask-native
/// normalisations the `native` scope selects. Both halves are
/// deterministic single steps composed into one pass: the native
/// normalisations are idempotent and cannot re-arm a rumdl fix, so the
/// pass's convergence is the rumdl loop's. A document nothing changes in
/// comes back byte-identical.
///
/// Under [`SpanOwnership::Managed`] the managed `## Comments` span is
/// masked before the rumdl loop and native normalisations run (the
/// allowed managed fold wrapper lines inside the span stay visible so
/// the masked document remains balanced HTML), then the original span
/// bytes are spliced back verbatim. The span is opaque to every fix rule;
/// `changed` and `fixed_rules` are reported against the original input,
/// and a rule whose fixes were all discarded by the restore is not
/// reported. Under [`SpanOwnership::Unowned`] the text runs unmasked (a
/// plain-Markdown target treats its user `## Comments` region as ordinary
/// content).
///
/// # Errors
///
/// [`LintError::Fix`] when the engine fails on the document or the span
/// cannot be relocated in the fixed output.
pub fn fix_markdown_scoped(
    text: &str,
    rules: &MarkdownRules,
    config: &rumdl_lib::config::Config,
    config_path: Option<&Path>,
    native: NativeFixScope,
    span: SpanOwnership,
) -> Result<FixPass, LintError> {
    let masked = mask_comments_span_for_fix(text, span);
    let engine_input = masked.as_deref().unwrap_or(text);
    let (fixed, mut fixed_rules, result) = run_fix_pipeline(
        text,
        engine_input,
        masked.is_some(),
        rules,
        config,
        config_path,
        native,
        span,
    )?;
    let changed = fixed != text;
    if !changed {
        fixed_rules.clear();
    } else if let Some(masked_input) = masked.as_deref() {
        // A rule whose fixes were all inside the restored span leaves no
        // trace in the final bytes; re-run the pass with the rule disabled
        // and keep it only when the restored output changes.
        fixed_rules.retain(|rule| {
            let mut probe_config = config.clone();
            let mut probe_native = native;
            match rule.as_str() {
                "TABLE-SEPARATOR" => probe_native.table_separator = false,
                "EOF" => probe_native.eof = false,
                _ => probe_config.global.unfixable.push(rule.clone()),
            }
            run_fix_pipeline(
                text,
                masked_input,
                true,
                rules,
                &probe_config,
                config_path,
                probe_native,
                span,
            )
            .map_or(true, |(candidate, _, _)| candidate != fixed)
        });
    }
    fixed_rules.sort();
    fixed_rules.dedup();
    Ok(FixPass {
        changed,
        text: fixed,
        fixed_rules,
        iterations: result.iterations,
        converged: result.converged,
        conflicting_rules: result.conflicting_rules,
        conflict_cycle: result.conflict_cycle,
    })
}

/// Apply one complete fix pass over `masked_input`: the rumdl fix loop,
/// then the native normalisations `native` selects, then — when
/// `restore_span` is set — the verbatim splice of `original`'s managed
/// comments span. Returns the final text, the applied rule names, and the
/// rumdl loop's result.
#[expect(
    clippy::too_many_arguments,
    reason = "the fix pipeline threads the caller's rule set, config, native scope, and span ownership; a wrapper struct would only rename them"
)]
fn run_fix_pipeline(
    original: &str,
    masked_input: &str,
    restore_span: bool,
    rules: &MarkdownRules,
    config: &rumdl_lib::config::Config,
    config_path: Option<&Path>,
    native: NativeFixScope,
    span: SpanOwnership,
) -> Result<(String, Vec<String>, rumdl_lib::fix_coordinator::FixResult), LintError> {
    let (mut fixed, result) =
        rumdl_lib::document_run::DocumentRun::new(masked_input, &rules.rules, config)
            .config_path(config_path)
            .source_file(None)
            .fix(FIX_MAX_ITERATIONS)
            .map_err(LintError::Fix)?;
    let mut fixed_rules: Vec<String> = result.fixed_rule_names.iter().cloned().collect();
    if native.table_separator {
        let clamped = crate::edit_ops::normalize_table_delimiters(&fixed);
        if clamped != fixed {
            fixed = clamped;
            fixed_rules.push("TABLE-SEPARATOR".to_string());
        }
    }
    if native.eof && span == SpanOwnership::Unowned {
        let canonical = canonical_eof(&fixed);
        if canonical != fixed {
            fixed = canonical;
            fixed_rules.push("EOF".to_string());
        }
    }
    if restore_span {
        restore_comments_span(original, &mut fixed)?;
    }
    Ok((fixed, fixed_rules, result))
}

/// Splice the managed `## Comments` span of `original` into `candidate`
/// verbatim, locating the span independently in each text.
fn restore_comments_span(original: &str, candidate: &mut String) -> Result<(), LintError> {
    let (original_start, original_end) =
        crate::comment::comments_span(original).ok_or_else(|| {
            LintError::Fix(
                "the managed ## Comments span could not be located in the input".to_string(),
            )
        })?;
    let (candidate_start, candidate_end) =
        crate::comment::comments_span(candidate).ok_or_else(|| {
            LintError::Fix(
                "the fix pass lost the managed ## Comments span; refusing to restore verbatim \
             bytes"
                    .to_string(),
            )
        })?;
    candidate.replace_range(
        candidate_start..candidate_end,
        &original[original_start..original_end],
    );
    Ok(())
}

/// The canonical EOF shape for the fix pass: exactly one trailing
/// newline in the text's own line-ending convention (CRLF when the text
/// uses it, mirroring the pass's line-ending restoration), with trailing
/// whitespace and blank lines collapsed. The LF shape is the writers'
/// own contract ([`crate::doc::ensure_single_trailing_newline`]); an
/// empty text stays empty, and byte-canonical text stays byte-identical.
#[must_use]
fn canonical_eof(text: &str) -> String {
    if text.contains("\r\n") {
        let mut out = text.trim_end().to_string();
        out.push_str("\r\n");
        return out;
    }
    crate::doc::ensure_single_trailing_newline(text)
}

/// The vault fix configuration: the `.rumdl.toml` `[global]` surface
/// (rule lists, flavor, fixable/unfixable, `respect-gitignore`) as a
/// rumdl `Config`, with canonical rule lists. `fixable` restricts the
/// fix dispatch when non-empty (the `--rules` allowlist); the vault's
/// own `unfixable` list still takes precedence.
///
/// # Errors
///
/// [`LintError::RuleConfig`] when the vault `.rumdl.toml` exists but
/// does not parse: a fix pass must never run under a silently
/// substituted rule set.
pub fn vault_fix_config(
    vault: &Vault,
    fixable: &[String],
) -> Result<rumdl_lib::config::Config, LintError> {
    let path = vault.root.join(".rumdl.toml");
    let mut config = match std::fs::read_to_string(&path) {
        Ok(text) => {
            let parsed = parse_rumdl_config(&text).map_err(|error| LintError::RuleConfig {
                path: PathBuf::from(crate::graph::vault_relative_path(vault, &path)),
                message: error.to_string(),
            })?;
            let mut config = rumdl_lib::config::Config::default();
            config.global = parsed.global;
            config
        }
        Err(_) => rumdl_lib::config::Config::default(),
    };
    if !fixable.is_empty() {
        config.global.fixable = fixable.to_vec();
    }
    config.canonicalize_rule_lists();
    Ok(config)
}

/// Resolve and validate requested fix-rule ids against the active rule
/// set: each id (canonical `MD0xx` form or a rumdl alias,
/// case-insensitive) must name an active rule; the returned list is
/// canonical, deduplicated, and sorted.
///
/// # Errors
///
/// [`UnknownRule`] naming the first id that matches no active rule.
pub fn resolve_fix_rules(
    rules: &MarkdownRules,
    ids: &[String],
) -> Result<Vec<String>, UnknownRule> {
    let active: std::collections::BTreeSet<&str> =
        rules.rules.iter().map(|rule| rule.name()).collect();
    let mut resolved = Vec::new();
    for id in ids {
        let canonical = rumdl_lib::config::resolve_rule_name(id);
        if !active.contains(canonical.as_str()) {
            return Err(UnknownRule { id: id.clone() });
        }
        resolved.push(canonical);
    }
    resolved.sort();
    resolved.dedup();
    Ok(resolved)
}

/// Whether a filename slug is the title-derived slug, allowing the
/// create path's collision counter: when the derived slug is already
/// taken in the status directory the writer appends `-2`, `-3`, … (the
/// first occupant keeps the bare slug), so a disambiguated filename is
/// the tool's own output rather than title drift.
fn slug_is_title_derived(actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    let Some(counter) = actual
        .strip_prefix(expected)
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    // The counter starts at 2 and is never zero-padded.
    !counter.starts_with('0')
        && counter.bytes().all(|byte| byte.is_ascii_digit())
        && counter.parse::<u32>().is_ok_and(|value| value >= 2)
}

/// Nask-native checks over one document, as findings. All shared context
/// comes from `input`; `path` is the file on disk (issue detection and
/// display paths derive from it), `text` the document to check.
#[expect(
    clippy::too_many_lines,
    reason = "the native rule catalogue is one flat sequence of independent checks; splitting would scatter rule ordering without removing a line"
)]
pub fn native_findings(input: &LintInput<'_>, path: &Path, text: &str) -> Vec<Finding> {
    let vault = input.vault;
    let schema = input.schema;
    let graph = input.graph;
    let machine = input.machine;
    let layout = input.layout;
    let issues = input.issues;
    let mut findings = Vec::new();
    let is_issue = path.starts_with(vault.issues_dir());
    let registered_type = input.register.declared_type(vault, path);
    let registered = registered_type.is_some();

    // FRONTMATTER YAML-syntax findings run on the raw frontmatter block,
    // so they fire even when the mapping itself fails to parse —
    // duplicate keys make serde_yaml reject the whole document. When
    // duplicates are present, the specific finding below replaces the
    // generic PARSE error.
    let frontmatter_lints = crate::parse::frontmatter_lints(text);
    let duplicate_keys = frontmatter_lints
        .iter()
        .any(|lint| lint.kind == crate::parse::FrontmatterLintKind::DuplicateKey);
    for lint in &frontmatter_lints {
        if let Some(finding) = conformance::frontmatter_finding(input.conformance, lint) {
            findings.push(Finding {
                rule: finding.rule.to_string(),
                severity: finding.severity,
                line: finding.line,
                column: 0,
                message: finding.message,
            });
        }
    }

    // Parse + frontmatter schema (reuses schema::validate_doc with the
    // CLI's type inference: issues validate as doc type `issue`).
    let parsed = match Document::parse(text) {
        Ok(doc) => doc,
        Err(_) if duplicate_keys => return findings,
        Err(error) => {
            findings.push(Finding {
                rule: "PARSE".to_string(),
                severity: Severity::Error,
                line: 0,
                column: 0,
                message: format!("document does not parse: {error}"),
            });
            return findings;
        }
    };
    let empty = serde_yaml::Mapping::new();
    let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
    let declared = frontmatter
        .get(serde_yaml::Value::String("type".to_string()))
        .and_then(serde_yaml::Value::as_str);
    let doc_type = if is_issue {
        "issue".to_string()
    } else if let Some(declared_type) = registered_type {
        declared_type.to_string()
    } else {
        declared.unwrap_or("doc").to_string()
    };
    // A registered file carries no frontmatter: its type is the register
    // entry's and its derived field set is `{type, title}` — title from
    // the first body heading, then the file stem.
    let registered_view = registered_type
        .map(|declared_type| crate::doc::registered_doc_view(path, &parsed.body, declared_type));
    if let Some(view) = &registered_view {
        for error in schema::validate_doc_errors(schema, &doc_type, &view.frontmatter) {
            findings.push(Finding {
                rule: "SCHEMA".to_string(),
                severity: Severity::Error,
                line: 0,
                column: 0,
                message: error.to_string(),
            });
        }
    } else if let Err(error) = schema::validate_doc(schema, &doc_type, frontmatter) {
        findings.push(Finding {
            rule: "SCHEMA".to_string(),
            severity: Severity::Error,
            line: 0,
            column: 0,
            message: error.to_string(),
        });
    }
    // Doc conformance (SECTIONS + FRONTMATTER): the per-type manifest in
    // schema.yaml declares the required/optional/repeatable body
    // sections and the frontmatter field types. Issue files run the
    // rules against the SYNTHESIZED issue spec — the fixed core plus
    // the declared `issue_fields:`: the FRONTMATTER
    // field-type rule enforces the declared user issue fields (the
    // fixed core carries no field_type constraints, and unknown
    // undeclared issue fields stay allowed — the phase-1 passthrough).
    // The synthesized spec carries no sections, so SECTIONS no-ops
    // safely; unknown undeclared headings in issue bodies are covered
    // by the issue-specific rules below. A registered target resolves
    // templated section names from its derived title and owns no
    // tool-managed sections; an unknown declared type has no spec, so no
    // section check runs.
    let conformance_spec = if is_issue {
        Some(schema::issue_spec_with(&schema.issue_fields))
    } else {
        schema.doc_types.get(&doc_type).cloned()
    };
    if let Some(spec) = &conformance_spec {
        let (validation_frontmatter, scope) = match &registered_view {
            Some(view) => (
                &view.frontmatter,
                conformance::SpecScope {
                    title: view.title_context(),
                    owns_managed_sections: false,
                },
            ),
            None => (frontmatter, conformance::SpecScope::docs_tree(frontmatter)),
        };
        for finding in conformance::check_spec_with(
            spec,
            input.conformance,
            input.doc_sections,
            &doc_type,
            validation_frontmatter,
            text,
            scope,
        ) {
            findings.push(Finding {
                rule: finding.rule.to_string(),
                severity: finding.severity,
                line: finding.line,
                column: 0,
                message: finding.message,
            });
        }
    }
    if is_issue && let Err(error) = schema::validate_issue_values(frontmatter) {
        findings.push(Finding {
            rule: "VALUE".to_string(),
            severity: Severity::Error,
            line: 0,
            column: 0,
            message: error.to_string(),
        });
    }

    // Wikilink targets must resolve in the vault graph (reuses the graph
    // module's resolution: exact relative path, then stem match, then
    // archived issue id). A dangling target whose id sits in the trash
    // archive gets a distinct message: the record is ephemeral
    // (gitignored), so the ref stays dangling, but naming the deletion
    // aids repair.
    // Per-file `dangling_links(display)` (O(L) through the stored graph
    // index) avoids the whole-vault `graph.dangling()` filtered to this
    // file — that whole-graph pass made vault-wide lint O(N²+NE)
    // aggregate. The result set is byte-identical (dangling_links IS the
    // per-source projection of the same dangling relation).
    let display = display_path(vault, path);
    // The native link checks read the same span-masked text the graph
    // extraction reads: the managed comments span is tool-owned comment
    // content, so no link inside it is a document link (WIKILINK,
    // MARKDOWN-LINK, AMBIGUOUS-WIKILINK and SELF-LINK share the scope by
    // construction). The mask preserves every byte offset outside the
    // span, so each finding keeps the original text's line and column.
    let docs_root = crate::graph::vault_relative_path(vault, &vault.docs_dir());
    let issues_root = crate::graph::vault_relative_path(vault, &vault.issues_dir());
    // A typed document's directory is part of its type's contract. The
    // storage trees hold tool-owned files, not content, and the roots are
    // already in the scan-key form the containment question needs.
    let placement_storage = crate::storage::StorageRoots::for_scan_keys(&docs_root, &issues_root);
    if !placement_storage.is_storage(Path::new(&display)) {
        placement_findings(input, path, &doc_type, &mut findings);
    }
    let masked = crate::graph::mask_managed_comments_span(&display, text, &docs_root, &issues_root);
    let link_text = masked.as_deref().unwrap_or(text);
    let dangling: std::collections::BTreeSet<String> =
        graph.dangling_links(&display).into_iter().collect();
    for link in extract_wikilinks(link_text) {
        if !dangling.contains(&link.target) {
            continue;
        }
        let (line, column) = line_col(link_text, link.start);
        let deleted = input
            .trashed
            .iter()
            .any(|id| id == &normalize_target(&link.target));
        let message = if deleted {
            format!(
                "[[{}]] references a deleted issue (in {}) — \
                 deleted issue refs stay dangling",
                link.target, input.links.trash_archive
            )
        } else {
            format!(
                "[[{}]] does not resolve to any doc or issue (the link renders as plain \
                 text)",
                link.target
            )
        };
        findings.push(Finding {
            rule: "WIKILINK".to_string(),
            severity: Severity::Error,
            line,
            column,
            message,
        });
    }

    // AMBIGUOUS-WIKILINK: a wikilink whose target's file stem matches more
    // than one node. An ambiguous stem binds no node at all, so the link is
    // dangling too; this lint names the candidates the bare stem could not
    // choose between. Severity from `conformance.stem_ambiguity` (warn by
    // default).
    if let Some(severity) = input.conformance.stem_ambiguity.as_lint_severity() {
        ambiguous_wikilink_findings(link_text, graph, severity, &mut findings);
    }

    // MARKDOWN-LINK: internal markdown-link destinations resolve STRICTLY
    // relative to the containing file — the second half of the
    // link-integrity invariant (the WIKILINK rule covers wikilinks). The
    // destination is lexically normalised against the source directory and
    // matched exactly; there is no stem, vault-root, slug, or archived-id
    // fallback. External URLs and fragment-only destinations (`#section` —
    // in-document anchors, MD051's surface) are not vault links and are
    // never flagged; destinations outside the vault-link rules (absolute
    // paths, non-`.md` paths, paths escaping the vault root or the content
    // roots) are skipped silently. A dead destination is an error, and so is
    // a wrong-form one: the vault-root and file-stem forms are reported as
    // errors carrying the corrected source-relative path (report-only, never
    // an autofix). A destination naming a deleted issue keeps the distinct
    // trash-archive wording.
    // The graph's own content roots — the configured trees plus the
    // register's resolvable keys — so the lint and the graph classify every
    // markdown destination through ONE reading.
    let roots = graph.content_roots();
    let resolve_exact =
        |_source: &str, candidate: &str| graph.resolve_exact_path(candidate).map(str::to_string);
    let resolve_stem = |stem: &str| graph.resolve_unique_stem(stem).map(str::to_string);
    for link in extract_markdown_links(link_text) {
        if is_external_url(&link.uri) || link.uri.starts_with('#') {
            continue;
        }
        let (line, column) = line_col(link_text, link.start);
        if input
            .trashed
            .iter()
            .any(|id| id == &normalize_target(&link.uri))
        {
            findings.push(Finding {
                rule: "MARKDOWN-LINK".to_string(),
                severity: Severity::Error,
                line,
                column,
                message: format!(
                    "[{}]({}) references a deleted issue (in {}) — \
                     deleted issue refs stay dangling",
                    link.label, link.uri, input.links.trash_archive
                ),
            });
            continue;
        }
        match crate::link_form::classify_with_roots(
            &link.uri,
            &display,
            roots,
            resolve_exact,
            resolve_stem,
        ) {
            crate::link_form::LinkClassification::Canonical
            | crate::link_form::LinkClassification::NonVault => {}
            legacy @ (crate::link_form::LinkClassification::LegacyRoot { .. }
            | crate::link_form::LinkClassification::LegacyStem { .. }) => {
                let corrected = crate::link_form::corrected_relative_with_roots(
                    &link.uri,
                    &display,
                    roots,
                    resolve_exact,
                    resolve_stem,
                )
                .unwrap_or_default();
                let reason = match legacy {
                    crate::link_form::LinkClassification::LegacyRoot { .. } => {
                        "resolves only at the vault root"
                    }
                    _ => "resolves only by file stem",
                };
                findings.push(Finding {
                    rule: "MARKDOWN-LINK".to_string(),
                    severity: Severity::Error,
                    line,
                    column,
                    message: format!(
                        "[{}]({}) {reason}; the canonical source-relative form is \
                         \"{corrected}\"",
                        link.label, link.uri
                    ),
                });
            }
            crate::link_form::LinkClassification::Dead => {
                findings.push(Finding {
                    rule: "MARKDOWN-LINK".to_string(),
                    severity: Severity::Error,
                    line,
                    column,
                    message: format!(
                        "[{}]({}) does not resolve relative to {display} (the link \
                         renders as plain text)",
                        link.label, link.uri
                    ),
                });
            }
        }
    }

    // SELF-LINK: a link whose target resolves to its own
    // source node — the inventory bookkeeping smell the integrity report
    // identifies. Never a defect (the link renders fine), so the severity
    // is configurable (`conformance.link_self`, warn by default). Both
    // link forms are checked: wikilinks and markdown links.
    if let Some(severity) = input.conformance.link_self.as_lint_severity() {
        let wikis = extract_wikilinks(link_text).into_iter().map(|link| {
            (
                link.start,
                link.target.clone(),
                format!("[[{}]]", link.target),
            )
        });
        let markdown = extract_markdown_links(link_text).into_iter().map(|link| {
            (
                link.start,
                link.uri.clone(),
                format!("[{}]({})", link.label, link.uri),
            )
        });
        for (offset, target, rendered) in wikis.chain(markdown) {
            if graph.resolve_target(&target) != Some(display.as_str()) {
                continue;
            }
            let (line, column) = line_col(link_text, offset);
            findings.push(Finding {
                rule: "SELF-LINK".to_string(),
                severity,
                line,
                column,
                message: format!(
                    "{rendered} is a self-link: the target resolves \
                                  to its own source node"
                ),
            });
        }
    }

    // Doc section rules (RELATED / HISTORY / COMMENTS): the canonical
    // tail order is `## Related` → `## History` (auto) → `## Comments`
    // (threaded elements), and `## Related` must carry links —
    // wikilinks or standard `[label](uri)` markdown links. Issue refs in
    // `## Related` must use the `[[PREFIX-xxxx]]` wikilink form; doc refs
    // are canonical source-relative paths or `http(s)://` URLs — the
    // vault-root and bare-stem legacy forms fail like a dead target,
    // carrying the corrected source-relative destination.
    // RELISSUE/RELTARGET severities come from the conformance config
    // (`relissue` / `reltarget`). A section the `doc_sections:` config
    // disables for the doc type is not linted (doc_sections config).
    // A registered file owns no managed tail: its `## History`,
    // `## Comments` and `## Related` headings are ordinary authored prose,
    // so the section-order and section-contract rules do not apply.
    if !registered {
        doc_section_findings(
            text,
            &parsed.body,
            graph,
            &display,
            input.conformance,
            input.doc_sections,
            &doc_type,
            &mut findings,
        );
    }

    // Issue files: layout, type, subtask invariants.
    if is_issue {
        for finding in layout {
            if finding.path == path {
                let detail = match finding.kind {
                    issue::LayoutFindingKind::FlatLayout => {
                        format!(
                            "file sits outside issues/<status>/ (expected issues/{}/)",
                            finding.status
                        )
                    }
                    issue::LayoutFindingKind::DirStatusMismatch => format!(
                        "file sits in issues/{}/ but status is {}",
                        finding
                            .path
                            .parent()
                            .and_then(|p| p.file_name())
                            .map_or_default(|n| n.to_string_lossy().to_string()),
                        finding.status
                    ),
                };
                findings.push(Finding {
                    rule: "LAYOUT".to_string(),
                    severity: Severity::Error,
                    line: 0,
                    column: 0,
                    message: detail,
                });
            }
        }
        if let Some(machine) = machine {
            let declared_type = declared.unwrap_or_default();
            if declared_type.is_empty() {
                findings.push(Finding {
                    rule: "TYPE".to_string(),
                    severity: Severity::Error,
                    line: 0,
                    column: 0,
                    message: format!(
                        "issue has no type field (defaults to {})",
                        machine.default_type()
                    ),
                });
            } else if machine.machine_for(declared_type).is_err() {
                findings.push(Finding {
                    rule: "TYPE".to_string(),
                    severity: Severity::Error,
                    line: 0,
                    column: 0,
                    message: format!(
                        "unknown issue type {declared_type:?} (valid: {})",
                        machine.valid_types().join(", ")
                    ),
                });
            }
        }
        let parsed_issue =
            issue::parse_issue(&crate::graph::vault_relative_path(input.vault, path), text);
        if let Ok(parsed_issue) = parsed_issue {
            if parsed_issue.status == issue::IssueStatus::Closed
                && let Some(items) = subtask::subtasks(&parsed_issue.body)
            {
                let unchecked = subtask::unchecked_count(&items);
                if unchecked > 0 {
                    findings.push(Finding {
                        rule: "SUBTASKS".to_string(),
                        severity: Severity::Error,
                        line: 0,
                        column: 0,
                        message: format!("issue closed with {unchecked} unchecked subtask(s)"),
                    });
                }
            }
            // Hierarchy: closed with open children (children known from
            // the full issue set).
            let children: Vec<&issue::Issue> = issues
                .iter()
                .filter(|candidate| candidate.parent.as_deref() == Some(parsed_issue.id.as_str()))
                .collect();
            let open_children = children
                .iter()
                .filter(|child| child.status != issue::IssueStatus::Closed)
                .count();
            if parsed_issue.status == issue::IssueStatus::Closed && open_children > 0 {
                findings.push(Finding {
                    rule: "HIERARCHY".to_string(),
                    severity: Severity::Error,
                    line: 0,
                    column: 0,
                    message: format!("issue closed with {open_children} open child(ren)"),
                });
            }
        }
    }

    // SUPERSEDE-* rules: hand-edited `supersedes` / `superseded_by` /
    // `related_issues` frontmatter. The vault-wide context (entities,
    // resolution, cycles) comes from `input.links`; tool-written state
    // is consistent by construction and produces no findings.
    if let Some(entity) = input
        .links
        .entities
        .iter()
        .find(|entity| entity.path == display)
    {
        findings.extend(link_findings(
            input.links,
            input.conformance,
            entity,
            input.trashed,
        ));
    }

    // ADR-IDENTITY: the ADR identity states no naming seam can prevent —
    // an `adr` document whose file name carries no ADR number, a
    // file-name / `adr`-field disagreement, and a number claimed by more
    // than one document. The claim ledger is the allocator's own (the
    // docs tree, file-name marker and field both claim, marker
    // case-insensitive).
    if path.starts_with(vault.docs_dir()) {
        findings.extend(adr_identity_findings(
            input.links,
            input.conformance,
            &display,
            &doc_type,
        ));
    }

    // DETAILS blocks (collapsible sections): structural validation —
    // an unterminated block swallows the rest of the document, a stray
    // `</details>` has no opener, an unclosed `<summary>` swallows the
    // block's content (all hard errors) — plus the summary convention
    // (a block without `<summary>` renders a default label; warn by
    // default, severity `details_summary`).
    let details_scan = crate::details::details_blocks(text);
    for block in &details_scan.blocks {
        if !block.closed {
            findings.push(Finding {
                rule: "DETAILS".to_string(),
                severity: Severity::Error,
                line: block.start_line,
                column: 0,
                message: format!(
                    "details block is never closed (the rest of the document is treated as \
                     its content) — closing </details> expected after line {}",
                    block.end_line
                ),
            });
        }
        if block.has_summary && !block.summary_closed {
            findings.push(Finding {
                rule: "DETAILS".to_string(),
                severity: Severity::Error,
                line: block.summary_line,
                column: 0,
                message: "details summary is never closed (<summary> swallows the block's \
                          content)"
                    .to_string(),
            });
        }
        if !block.has_summary
            && let Some(severity) = input.conformance.details_summary.as_lint_severity()
        {
            findings.push(Finding {
                rule: "DETAILS".to_string(),
                severity,
                line: block.start_line,
                column: 0,
                message: "details block has no <summary> (renderers show a default \
                          'Details' label)"
                    .to_string(),
            });
        }
    }
    for line in &details_scan.stray_closes {
        findings.push(Finding {
            rule: "DETAILS".to_string(),
            severity: Severity::Error,
            line: *line,
            column: 0,
            message: "stray </details> with no matching <details>".to_string(),
        });
    }

    // TABLE-SEPARATOR: a GFM table delimiter cell with more than three
    // hyphens (e.g. `| ----- |`). The canonical delimiter is exactly
    // `---` (alignment colons preserved: `:---`, `:---:`, `---:`).
    // rumdl's MD060 compact formatter preserves over-long separators
    // verbatim, so nask flags them itself — and normalizes them on doc
    // writes. Runs for docs and issues (both share this
    // native path; table-shaped lines inside code fences are not
    // tables). Severity from `conformance.table_separator` (error by
    // default).
    if let Some(severity) = input.conformance.table_separator.as_lint_severity() {
        for (line, cell) in crate::edit_ops::overlong_table_delimiters(text) {
            findings.push(Finding {
                rule: "TABLE-SEPARATOR".to_string(),
                severity,
                line,
                column: 0,
                message: format!(
                    "table delimiter cell {cell:?} has more than 3 hyphens — the canonical \
                     delimiter is exactly --- (3 dashes; alignment colons preserved: :---, \
                     :---:, ---:); doc writes normalize it automatically"
                ),
            });
        }
    }

    // ── Slug-aware naming lint rules ───────────────────────────────

    // SLUG-MISMATCH: the filename slug does not match the title-derived
    // slug (issue files only).
    if is_issue && let Some(severity) = input.conformance.slug_mismatch.as_lint_severity() {
        let expected_slug = crate::ids::slugify(
            frontmatter
                .get(Value::String("title".to_string()))
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let actual_slug = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|stem| {
                // Strip the ID prefix: `<PREFIX>-<6-base36>-`
                let id = frontmatter
                    .get(Value::String("id".to_string()))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let id_prefix = format!("{id}-");
                stem.strip_prefix(&id_prefix).map(str::to_string)
            })
            .unwrap_or_default();
        if !expected_slug.is_empty() && !slug_is_title_derived(&actual_slug, &expected_slug) {
            findings.push(Finding {
                rule: "SLUG-MISMATCH".to_string(),
                severity,
                line: 0,
                column: 0,
                message: format!(
                    "filename slug {actual_slug:?} does not match title-derived slug \
                     {expected_slug:?} (the title does not derive this slug — retitle \
                     through the issue update command or the issue_update tool to \
                     regenerate the slug, or restore the title)"
                ),
            });
        }
    }

    // MISSING-PROJECT / UNKNOWN-PROJECT: project field validation when
    // projects: is configured (issue files only).
    if is_issue {
        let configured = input.vault.projects();
        let declared_project = frontmatter
            .get(Value::String("project".to_string()))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if configured.is_some() {
            if declared_project.is_none()
                && let Some(severity) = input.conformance.missing_project.as_lint_severity()
            {
                findings.push(Finding {
                    rule: "MISSING-PROJECT".to_string(),
                    severity,
                    line: 0,
                    column: 0,
                    message: "issue is missing the project field but projects: is configured \
                              in nask.yaml"
                        .to_string(),
                });
            } else if let Some(proj) = declared_project
                && let Some(ref valid) = configured
                && !valid.iter().any(|name| name == proj)
                && let Some(severity) = input.conformance.unknown_project.as_lint_severity()
            {
                findings.push(Finding {
                    rule: "UNKNOWN-PROJECT".to_string(),
                    severity,
                    line: 0,
                    column: 0,
                    message: format!(
                        "project {proj:?} is not in the configured projects: list ({})",
                        valid.join(", ")
                    ),
                });
            }
        }
    }

    findings.sort_by(|a, b| {
        (a.line, a.column, &a.rule, &a.message).cmp(&(b.line, b.column, &b.rule, &b.message))
    });
    findings
}

/// Byte offset → 1-based (line, column).
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(1, |s| s.chars().count() + 1);
    (line, column)
}

/// AMBIGUOUS-WIKILINK: a wikilink whose target's file stem matches more
/// than one node in the vault graph and which therefore binds none of
/// them. An ambiguous stem binds no node — the link is dangling as well as
/// ambiguous — so this rule names the candidates the bare stem could not
/// choose between, and a path-qualified target is the way to pick one. A
/// target the resolver binds is never reported, whatever its stem
/// collides with. One finding per ambiguous link, on the link's line.
/// `severity` comes from `conformance.stem_ambiguity` (warn by default).
pub fn ambiguous_wikilink_findings(
    text: &str,
    graph: &Graph,
    severity: Severity,
    findings: &mut Vec<Finding>,
) {
    // Build a map from file stem (lowercased for case-insensitive
    // comparison) to the set of node paths sharing that stem. The map is
    // precomputed in the graph's construction pass — reading
    // it per file is O(targets), not an O(N) rebuild over every node per
    // file (which made vault-wide lint super-linear even without links).
    #[cfg(test)]
    crate::graph::stems_probe::bump(); // one read of the precomputed map per file
    let stem_to_paths = graph.index_stems_ci();

    for link in extract_wikilinks(text) {
        // A target the resolver binds is not ambiguous. The rule's subject
        // is the stem no node took — a link that resolves needs no remedy,
        // and a path-qualified target (the remedy the report names) is a
        // path, not a stem. Without the guard, the file a rename has just
        // re-qualified would be reported as the very ambiguity the
        // qualifier removes.
        if graph.resolve_target(&link.target).is_some() {
            continue;
        }
        let normalized = normalize_target(&link.target);
        let Some(target_stem) = std::path::Path::new(&normalized)
            .file_stem()
            .and_then(|s| s.to_str())
        else {
            continue;
        };
        let candidates = stem_to_paths
            .get(&target_stem.to_lowercase())
            .map_or(&[][..], Vec::as_slice);
        if candidates.len() <= 1 {
            continue;
        }
        let (line, column) = line_col(text, link.start);
        let mut sorted: Vec<&str> = candidates.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        // Show up to two candidates in the message (more are truncated).
        let names: Vec<String> = sorted
            .iter()
            .take(2)
            .map(|p| p.strip_suffix(".md").unwrap_or(p).to_string())
            .collect();
        let extra = if sorted.len() > 2 {
            format!(" and {} more", sorted.len() - 2)
        } else {
            String::new()
        };
        findings.push(Finding {
            rule: "AMBIGUOUS-WIKILINK".to_string(),
            severity,
            line,
            column,
            message: format!(
                "[[{}]] matches multiple files by stem: {}{extra} — \
                 none is bound (a bare stem cannot pick one of them; \
                 use a path-qualified target to disambiguate)",
                link.target,
                names.join(", "),
            ),
        });
    }
}

/// The severity both PLACEMENT emitters report at: the docs-tree base rule
/// and the register-type membership rule share one constant so a promotion
/// flips both together.
const PLACEMENT_SEVERITY: Severity = Severity::Warning;

/// PLACEMENT: a typed document outside its type's directory, or a register
/// type outside its consumer-fixed legal set. For a docs-tree type a type's
/// declared directory is its base, and the first directory segment beneath
/// that base is the document's group, so a grouped document is conformant at
/// any depth. A register type's legal set is membership — a legal location
/// outside the docs tree is clean — and a type with an empty set is never a
/// finding.
fn placement_findings(
    input: &LintInput<'_>,
    path: &Path,
    doc_type: &str,
    findings: &mut Vec<Finding>,
) {
    let vault = input.vault;
    if path.starts_with(vault.issues_dir()) {
        return;
    }
    let display = display_path(vault, path);
    if let Some(legal) = crate::config::register_doc_type_legal_locations(vault, doc_type) {
        if let Some(finding) = register_placement_finding(doc_type, &display, &legal) {
            findings.push(finding);
        }
        return;
    }
    if !path.starts_with(vault.docs_dir()) {
        return;
    }
    let Some(base) = input.placement.dir(doc_type) else {
        return;
    };
    if path.starts_with(&base) {
        return;
    }
    findings.push(Finding {
        rule: "PLACEMENT".to_string(),
        severity: PLACEMENT_SEVERITY,
        line: 0,
        column: 0,
        message: format!(
            "a document of type {doc_type} belongs under {}/ — this one is \
             at {display}; move it under that directory, or declare the type that \
             matches where it lives",
            crate::graph::vault_relative_path(vault, &base),
        ),
    });
}

/// The register-type membership finding: a document of a register type
/// outside the legal set its consumer reads. A legal member and a type
/// with no consumer-imposed location both produce nothing.
fn register_placement_finding(doc_type: &str, display: &str, legal: &[String]) -> Option<Finding> {
    if legal.is_empty() || legal.iter().any(|location| location == display) {
        return None;
    }
    let remedy = if legal.len() == 1 {
        "there"
    } else {
        "to one of those locations"
    };
    Some(Finding {
        rule: "PLACEMENT".to_string(),
        severity: PLACEMENT_SEVERITY,
        line: 0,
        column: 0,
        message: format!(
            "a document of type {doc_type} is read by its consumer at {} — this one is \
             at {display}; move it {remedy}, or change its declared type",
            crate::config::register_legal_locations_phrase(legal),
        ),
    })
}

/// The doc section rules: `RELATED` (a `## Related` section with neither
/// wikilinks nor standard links; markdown links targeting `issues/`
/// paths — the always-broken path form; doc-path targets that must be
/// canonical source-relative or `http(s)://`), `HISTORY` (a section other
/// than `## Comments` after `## History`), and `COMMENTS` (an unparseable
/// comments block, or a section after `## Comments`). The canonical tail
/// order is `## Related` → `## History` → `## Comments`.
/// RELISSUE/RELTARGET severities come from `conformance` (`relissue` /
/// `reltarget`, error by default).
#[expect(
    clippy::too_many_lines,
    reason = "one walker emitting the RELATED/HISTORY/COMMENTS section rules in canonical tail order; splitting would reorder findings"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "one walker emitting the section rules; the source path and the reported type are plain &str slices threaded from the lint caller"
)]
fn doc_section_findings(
    text: &str,
    body: &str,
    graph: &Graph,
    source_path: &str,
    conformance: &ConformanceConfig,
    doc_sections: &DocSectionsConfig,
    doc_type: &str,
    findings: &mut Vec<Finding>,
) {
    let body_offset = text.len() - body.len();
    let headings = crate::fold::span_scoped_flat_headings(body);
    let line_of = |offset: usize| {
        let full = body_offset + offset.min(body.len());
        text[..full.min(text.len())]
            .bytes()
            .filter(|b| *b == b'\n')
            .count()
            + 1
    };
    let section = |title: &str| {
        headings
            .iter()
            .find(|heading| heading.level >= 2 && heading.title == title)
    };

    // RELATED: the section must carry links — wikilinks or standard
    // `[label](uri)` markdown links; anything else renders no links at
    // all (dangling targets are flagged by WIKILINK already). Markdown
    // links in the section are additionally validated: `issues/...`
    // targets are the always-broken path form (RELISSUE), and the
    // remaining targets take the RELTARGET class check: a canonical
    // source-relative path or an `http(s)://` URL is clean, the
    // vault-root and bare-stem legacy forms fail like a dead target
    // (carrying the corrected source-relative destination), and any
    // other form is the class error. Skipped entirely when the type
    // disables `related` (doc_sections:).
    if doc_sections.enabled(doc_type, Section::Related)
        && let Some(related) = section("Related")
    {
        let folded_tail_start = crate::details::details_blocks(body)
            .blocks
            .iter()
            .filter(|block| {
                crate::fold::is_managed_summary(&block.summary)
                    && block.start > related.start
                    && block.start < related.end
            })
            .map(|block| block.start)
            .min()
            .unwrap_or(related.end);
        let content = &body[related.start..folded_tail_start];
        // Commented-out placeholder skeletons (template `## Related`
        // scaffolds) are exempt: a section whose only content
        // is HTML comments is a deliberate scaffold, not prose without
        // links. Real prose without links still warns. The heading line
        // itself is not content — only what follows it counts.
        let after_heading = content.find('\n').map_or(content, |nl| &content[nl + 1..]);
        let visible = crate::parse::strip_html_comments(after_heading);
        if extract_wikilinks(content).is_empty()
            && extract_markdown_links(content).is_empty()
            && !visible.trim().is_empty()
        {
            findings.push(Finding {
                rule: "RELATED".to_string(),
                severity: Severity::Warning,
                line: line_of(related.start),
                column: 0,
                message: "## Related has no links (expected [[wikilinks]] or [label](path) \
                           standard links)"
                    .to_string(),
            });
        }
        // The configured content roots: the RELISSUE /
        // RELTARGET classification follows `paths.docs` / `paths.issues`,
        // never the literal defaults. The RELTARGET class is a canonical
        // source-relative path or an `http(s)://` URL; the vault-root path
        // form fails like a dead source-relative target (carrying the
        // corrected source-relative destination), and any other form is the
        // class error.
        let issues_root = graph.issue_root();
        let issue_prefix = format!("{issues_root}/");
        let roots = graph.content_roots();
        let resolve_exact = |_source: &str, candidate: &str| {
            graph.resolve_exact_path(candidate).map(str::to_string)
        };
        let resolve_stem = |stem: &str| graph.resolve_unique_stem(stem).map(str::to_string);
        for link in extract_markdown_links(content) {
            let uri = &link.uri;
            // `link.start` is an offset into `content` (the Related
            // slice); re-base it onto the body before converting.
            let line = line_of(related.start + link.start);
            // The convention is spelling-independent: a destination that
            // RESOLVES into the issues tree is the always-broken path
            // form whatever the caller typed (`issues/open/x.md` and
            // `../issues/open/x.md` are the same file). The raw-prefix
            // test stays for the external-store case, where the
            // configured prefix is an absolute path a relative
            // destination can never normalise onto.
            let resolved_issues =
                crate::link_form::vault_path_of(source_path, uri).is_some_and(|candidate| {
                    candidate == issues_root || candidate.starts_with(&issue_prefix)
                });
            if uri.starts_with(&issue_prefix) || resolved_issues {
                if let Some(severity) = conformance.relissue.as_lint_severity() {
                    findings.push(Finding {
                        rule: "RELISSUE".to_string(),
                        severity,
                        line,
                        column: 0,
                        message: format!(
                            "issue refs must use [[PREFIX-xxxx]] — issue paths change on \
                             status move and compact to the archive ({uri})"
                        ),
                    });
                }
                continue;
            }
            // External URLs and in-document anchors are not vault targets
            // (MD051 owns anchor validity).
            if uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with('#') {
                continue;
            }
            let Some(severity) = conformance.reltarget.as_lint_severity() else {
                continue;
            };
            match crate::link_form::classify_with_roots(
                uri,
                source_path,
                roots,
                resolve_exact,
                resolve_stem,
            ) {
                crate::link_form::LinkClassification::Canonical => {}
                crate::link_form::LinkClassification::NonVault => {
                    findings.push(Finding {
                        rule: "RELTARGET".to_string(),
                        severity,
                        line,
                        column: 0,
                        message: format!(
                            "Related link uri {uri:?} must be a source-relative path or \
                             http(s):// URL"
                        ),
                    });
                }
                legacy @ (crate::link_form::LinkClassification::LegacyRoot { .. }
                | crate::link_form::LinkClassification::LegacyStem { .. }) => {
                    let corrected = crate::link_form::corrected_relative_with_roots(
                        uri,
                        source_path,
                        roots,
                        resolve_exact,
                        resolve_stem,
                    )
                    .unwrap_or_default();
                    let reason = match legacy {
                        crate::link_form::LinkClassification::LegacyRoot { .. } => {
                            "resolves only at the vault root"
                        }
                        _ => "resolves only by file stem",
                    };
                    findings.push(Finding {
                        rule: "RELTARGET".to_string(),
                        severity: Severity::Error,
                        line,
                        column: 0,
                        message: format!(
                            "[{}]({uri}) {reason}; the canonical source-relative form is \
                             \"{corrected}\"",
                            link.label
                        ),
                    });
                }
                crate::link_form::LinkClassification::Dead => {
                    findings.push(Finding {
                        rule: "RELTARGET".to_string(),
                        severity,
                        line,
                        column: 0,
                        message: format!(
                            "[{}]({uri}) does not resolve relative to {source_path} (the \
                             link renders as plain text)",
                            link.label
                        ),
                    });
                }
            }
        }
    }

    // HISTORY: fixed at the end — only `## Comments` may follow.
    // Skipped when the type disables `history` (doc_sections:).
    if doc_sections.enabled(doc_type, Section::History)
        && let Some(history) = section("History")
        && let Some(violation) = headings.iter().find(|heading| {
            heading.start > history.start
                && heading.level <= history.level
                && !(heading.level == 2 && heading.title == "Comments")
        })
    {
        findings.push(Finding {
            rule: "HISTORY".to_string(),
            severity: Severity::Warning,
            line: line_of(violation.start),
            column: 0,
            message: "## History must be the last section (only ## Comments may follow)"
                .to_string(),
        });
    }

    // COMMENTS: the threaded section must parse, and the section is
    // the last one. Skipped when the type disables `comments`
    // (doc_sections:).
    if doc_sections.enabled(doc_type, Section::Comments) {
        let comments_headings: Vec<_> = headings
            .iter()
            .filter(|heading| heading.level >= 2 && heading.title == "Comments")
            .collect();
        for (index, comments_heading) in comments_headings.iter().enumerate() {
            // Parse each section in isolation (the slice starts at its own
            // heading), so a second, malformed section is flagged too.
            if let Err(error) =
                crate::comment::comments(&body[comments_heading.start..comments_heading.end])
            {
                findings.push(Finding {
                    rule: "COMMENTS".to_string(),
                    severity: Severity::Error,
                    line: line_of(comments_heading.start),
                    column: 0,
                    message: format!("malformed comments block: {error}"),
                });
            }
            if let Some(violation) = comments_headings.get(index + 1).copied().or_else(|| {
                headings.iter().find(|heading| {
                    heading.start > comments_heading.start
                        && heading.level <= comments_heading.level
                })
            }) {
                findings.push(Finding {
                    rule: "COMMENTS".to_string(),
                    severity: Severity::Warning,
                    line: line_of(violation.start),
                    column: 0,
                    message: "## Comments must be the last section".to_string(),
                });
            }
        }
    }
}

/// Everything a lint run needs beyond the file path: shared context
/// collected once per vault and reused for every file. Keeps [`lint_file`]
/// callable with two arguments instead of eight.
pub struct LintInput<'a> {
    /// The vault being linted (root + issues dir, display paths).
    pub vault: &'a Vault,
    /// The type→directory table this run resolves placement from: the
    /// config is read once when the table is built, never per document.
    pub placement: PlacementTable,
    /// The vault's `managed_paths:` register, read once per run: a
    /// registered path's declared type and membership come from this
    /// snapshot, never a per-file config read.
    pub register: crate::target::RegisterSnapshot,
    /// The doc/issue frontmatter schema.
    pub schema: &'a schema::DocSchema,
    /// The doc-conformance configuration (per-rule severities + strict
    /// extra-section policy).
    pub conformance: &'a ConformanceConfig,
    /// The built-in doc-section configuration (`doc_sections:` in
    /// nask.yaml): a disabled section for a doc type is not linted
    /// (RELATED/HISTORY/COMMENTS rules skip it).
    pub doc_sections: &'a DocSectionsConfig,
    /// The active markdown rule set.
    pub rules: &'a MarkdownRules,
    /// Wikilink graph over the whole vault.
    pub graph: &'a Graph,
    /// Issue type machine (`None` when the vault has none configured).
    pub machine: Option<&'a TypeMachine>,
    /// Vault-wide layout findings (issue files only).
    pub layout: &'a [issue::LayoutFinding],
    /// All parsed issues (hierarchy checks).
    pub issues: &'a [issue::Issue],
    /// Effective trash-archive ids (deleted issues). Used to give a
    /// dangling `[[PREFIX-xxxx]]` a distinct "references a deleted
    /// issue" message; the graph itself has no deleted nodes.
    pub trashed: &'a [String],
    /// The vault-wide supersedes/related-issues context (the
    /// SUPERSEDE-* rules).
    pub links: &'a LinkLintContext,
    /// The embedded-block parser mode (`lint.blocks:` in nask.yaml):
    /// heuristic (structural validators) or strict (official parsers
    /// with diagnostics). Never `None` — the vault default is
    /// [`BlockParserMode::Heuristic`].
    pub blocks_mode: BlockParserMode,
}

/// One file-backed entity's supersedes-related frontmatter (a live doc
/// or issue) — the per-file input of the SUPERSEDE-* and BLOCKED-* rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEntity {
    /// The canonical id (frontmatter `id` for docs, issue id).
    pub id: String,
    /// The vault-relative display path (`docs/...`, `issues/...`).
    pub path: String,
    /// The `supersedes` list as written.
    pub supersedes: Vec<String>,
    /// The `superseded_by` list as written.
    pub superseded_by: Vec<String>,
    /// The `related_issues` list as written.
    pub related_issues: Vec<String>,
    /// The `blocked_by` list as written.
    pub blocked_by: Vec<String>,
    /// The `blocks` list as written.
    pub blocks: Vec<String>,
    /// The ADR number of an ADR doc (`adr: "ADR-NNNN"`), `None` for
    /// everything else.
    pub adr: Option<u32>,
}

/// One docs-tree document's ADR identity claim: the number its file name
/// carries and the number its `adr` field carries, as the ADR allocator
/// reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdrIdentityClaim {
    /// The number the file name carries (`ADR-NNNN` marker, matched
    /// case-insensitively), when it carries one.
    pub name_number: Option<u32>,
    /// The number the frontmatter `adr` field carries, when it carries a
    /// parseable one.
    pub field_number: Option<u32>,
    /// The frontmatter type the document declares, when it declares one.
    pub declared_type: Option<String>,
}

impl AdrIdentityClaim {
    /// Every number the document claims — the file name's and the `adr`
    /// field's — sorted and deduplicated.
    #[must_use]
    pub fn numbers(&self) -> Vec<u32> {
        let mut numbers: Vec<u32> = self
            .name_number
            .into_iter()
            .chain(self.field_number)
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        numbers
    }
}

/// The vault-wide context of the SUPERSEDE-*, BLOCKED-*, and
/// ADR-IDENTITY rules: every file-backed entity, the resolvable id set
/// (live docs, live issues, closed-archived issues), the edge lists of
/// every resolvable node (archived records included), the ADR numbers,
/// the ADR identity claims and duplicate numbers, and the detected
/// cycles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkLintContext {
    /// File-backed entities (live docs + live issues).
    pub entities: Vec<LinkEntity>,
    /// Resolvable ids: entity ids plus closed-archived issue ids.
    pub live: std::collections::BTreeSet<String>,
    /// `supersedes` edge lists of every resolvable node that has edges
    /// (entities + archived issues) — the cycle walk's edge source.
    pub supersedes_of: std::collections::BTreeMap<String, Vec<String>>,
    /// `superseded_by` edge lists of every resolvable node (entities +
    /// archived issues) — the symmetry rule's mirror source.
    pub superseded_by_of: std::collections::BTreeMap<String, Vec<String>>,
    /// `blocked_by` edge lists of every resolvable node that has edges
    /// (entities + archived issues) — the dependency cycle walk's edge
    /// source.
    pub blocked_by_of: std::collections::BTreeMap<String, Vec<String>>,
    /// `blocks` edge lists of every resolvable node that has edges
    /// (entities + archived issues) — the dependency cycle walk's
    /// inverse edge source.
    pub blocks_of: std::collections::BTreeMap<String, Vec<String>>,
    /// ADR numbers of ADR docs (docs only — issues carry no number).
    pub adr: std::collections::BTreeMap<String, u32>,
    /// ADR identity claims across the docs tree (file-name marker and
    /// `adr` field, the allocator's own ledger), keyed by display path.
    pub adr_claims: std::collections::BTreeMap<String, AdrIdentityClaim>,
    /// Numbers claimed by more than one document: number → every holder's
    /// display path, in path order.
    pub adr_duplicates: std::collections::BTreeMap<u32, Vec<String>>,
    /// Detected supersedes cycles, each a path `[n0, n1, ..., n0]` with
    /// `n0` the lexicographically smallest *file-backed* node of the
    /// cycle — the file that reports it.
    pub cycles: Vec<Vec<String>>,
    /// Detected non-self dependency cycles, each a path
    /// `[n0, n1, ..., n0]` with `n0` the lexicographically smallest
    /// *file-backed* node of the cycle — the file that reports it.
    /// Self-edges are the BLOCKED-SELF rule's report, never a cycle.
    pub blocked_cycles: Vec<Vec<String>>,
    /// The configured trash-archive display path (vault-relative): every
    /// deleted-issue finding names the REAL archive under custom
    /// `paths.issues` layouts, never the default literal.
    pub trash_archive: String,
}

/// Read a string-list frontmatter field (absent or non-list → empty).
fn frontmatter_list(frontmatter: &serde_yaml::Mapping, key: &str) -> Vec<String> {
    frontmatter
        .get(serde_yaml::Value::String(key.to_string()))
        .and_then(serde_yaml::Value::as_sequence)
        .map_or_else(Vec::new, |seq| {
            seq.iter()
                .filter_map(serde_yaml::Value::as_str)
                .map(str::to_string)
                .collect()
        })
}

/// The ADR number of a doc frontmatter (`adr: "ADR-NNNN"`), if present.
fn frontmatter_adr(frontmatter: &serde_yaml::Mapping) -> Option<u32> {
    let adr = frontmatter
        .get(serde_yaml::Value::String("adr".to_string()))
        .and_then(serde_yaml::Value::as_str)?;
    let digits = adr.strip_prefix("ADR-")?;
    digits.parse::<u32>().ok()
}

/// The lint-side view of one ledger claim.
fn adr_identity_claim(claim: &crate::doc::AdrClaim) -> AdrIdentityClaim {
    AdrIdentityClaim {
        name_number: claim.name_number,
        field_number: claim.field_number,
        declared_type: claim.declared_type.clone(),
    }
}

/// Collect the file-backed entities and the ADR identity claims of the
/// link context in ONE docs walk: the docs (frontmatter scan, best-effort
/// — unreadable/unparseable files still claim a file-name number, they
/// surface as PARSE findings) and the given parsed issues. The claims use
/// the allocator's own claim parser, so lint and the allocation seams
/// answer from one place.
///
/// # Errors
///
/// [`LintError::Index`] when the docs walk fails.
fn link_entities(
    vault: &Vault,
    issues: &[issue::Issue],
) -> Result<
    (
        Vec<LinkEntity>,
        std::collections::BTreeMap<String, AdrIdentityClaim>,
    ),
    LintError,
> {
    let mut entities = Vec::new();
    let mut adr_claims = std::collections::BTreeMap::new();
    for path in crate::index::markdown_files(vault, &vault.docs_dir())? {
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| Document::parse(&text).ok());
        let frontmatter = parsed.as_ref().and_then(|doc| doc.frontmatter.as_ref());
        let display = display_path(vault, &path);
        let claim = crate::doc::AdrClaim::from_frontmatter(path, frontmatter);
        adr_claims.insert(display.clone(), adr_identity_claim(&claim));
        let Some(frontmatter) = frontmatter else {
            continue;
        };
        let Some(id) = frontmatter
            .get(serde_yaml::Value::String("id".to_string()))
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        entities.push(LinkEntity {
            id,
            path: display,
            supersedes: frontmatter_list(frontmatter, "supersedes"),
            superseded_by: frontmatter_list(frontmatter, "superseded_by"),
            related_issues: frontmatter_list(frontmatter, "related_issues"),
            blocked_by: frontmatter_list(frontmatter, "blocked_by"),
            blocks: frontmatter_list(frontmatter, "blocks"),
            adr: frontmatter_adr(frontmatter),
        });
    }
    let issues_root = crate::graph::vault_relative_path(vault, &vault.issues_dir());
    for parsed in issues {
        let filename = crate::ids::issue_filename(&parsed.id, &parsed.slug);
        // The entity path is the CONFIGURED issue path,
        // mirroring `display_path` for docs — cycle reports and
        // symmetry messages name the real file.
        let path = match &parsed.project {
            Some(proj) if !proj.is_empty() => {
                format!("{issues_root}/{proj}/{}/{filename}", parsed.status)
            }
            _ => format!("{issues_root}/{}/{filename}", parsed.status),
        };
        entities.push(LinkEntity {
            id: parsed.id.clone(),
            path,
            supersedes: parsed.supersedes.clone(),
            superseded_by: parsed.superseded_by.clone(),
            related_issues: parsed.related_issues.clone(),
            blocked_by: parsed.blocked_by.clone(),
            blocks: parsed.blocks.clone(),
            adr: None,
        });
    }
    Ok((entities, adr_claims))
}

/// Collect the vault-wide supersedes/related-issues and dependency-edge
/// context: the file-backed entities (docs and parsed issues) and the
/// closed-archived issue records. Resolvable ids are entity ids plus
/// archived issue ids; cycles are found by a per-entity DFS that reports
/// each cycle once, on the lexicographically smallest file-backed node
/// of the cycle (an all-archived cycle has no file to report on and is
/// not reported — archived records are append-only history). The ADR
/// identity claims ride the same docs walk through the allocator's own
/// claim parser, so lint and the allocation seams answer from one place.
///
/// # Errors
///
/// [`LintError::Index`] / [`LintError::Archive`] when the vault walks
/// fail.
pub fn link_lint_context(
    vault: &Vault,
    issues: &[issue::Issue],
) -> Result<LinkLintContext, LintError> {
    let (entities, adr_claims) = link_entities(vault, issues)?;
    let archived = crate::archive::closed_effective_records(vault)?;
    let mut live = std::collections::BTreeSet::new();
    let mut supersedes_of = std::collections::BTreeMap::new();
    let mut superseded_by_of = std::collections::BTreeMap::new();
    let mut blocked_by_of = std::collections::BTreeMap::new();
    let mut blocks_of = std::collections::BTreeMap::new();
    let mut adr = std::collections::BTreeMap::new();
    for entity in &entities {
        live.insert(entity.id.clone());
        if !entity.supersedes.is_empty() {
            supersedes_of.insert(entity.id.clone(), entity.supersedes.clone());
        }
        if !entity.superseded_by.is_empty() {
            superseded_by_of.insert(entity.id.clone(), entity.superseded_by.clone());
        }
        if !entity.blocked_by.is_empty() {
            blocked_by_of.insert(entity.id.clone(), entity.blocked_by.clone());
        }
        if !entity.blocks.is_empty() {
            blocks_of.insert(entity.id.clone(), entity.blocks.clone());
        }
        if let Some(number) = entity.adr {
            adr.insert(entity.id.clone(), number);
        }
    }
    for record in archived {
        live.insert(record.id.clone());
        if !record.supersedes.is_empty() {
            supersedes_of.insert(record.id.clone(), record.supersedes);
        }
        if !record.superseded_by.is_empty() {
            superseded_by_of.insert(record.id.clone(), record.superseded_by);
        }
        if !record.blocked_by.is_empty() {
            blocked_by_of.insert(record.id.clone(), record.blocked_by);
        }
        if !record.blocks.is_empty() {
            blocks_of.insert(record.id.clone(), record.blocks);
        }
    }
    let cycles = find_supersede_cycles(&entities, &live, &supersedes_of);
    let blocked_cycles = find_blocked_cycles(&entities, &live, &blocked_by_of, &blocks_of);
    let mut holders_by_number: std::collections::BTreeMap<u32, Vec<String>> =
        std::collections::BTreeMap::new();
    for (path, claim) in &adr_claims {
        for number in claim.numbers() {
            holders_by_number
                .entry(number)
                .or_default()
                .push(path.clone());
        }
    }
    let adr_duplicates = holders_by_number
        .into_iter()
        .filter(|(_, holders)| holders.len() > 1)
        .collect();
    Ok(LinkLintContext {
        entities,
        live,
        supersedes_of,
        superseded_by_of,
        blocked_by_of,
        blocks_of,
        adr,
        adr_claims,
        adr_duplicates,
        cycles,
        blocked_cycles,
        trash_archive: crate::graph::vault_relative_path(
            vault,
            &crate::archive::trash_archive_path(vault),
        ),
    })
}

/// Find supersedes cycles: a DFS from every entity walks `supersedes`
/// edges; a walk that returns to its start is a cycle. Each cycle is
/// reported once, on the lexicographically smallest file-backed node of
/// the cycle (the entity that will report the finding). Back edges to
/// ancestors and unresolvable targets terminate a walk — the walk stays
/// on simple paths, so it always terminates.
fn find_supersede_cycles(
    entities: &[LinkEntity],
    live: &std::collections::BTreeSet<String>,
    supersedes_of: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<Vec<String>> {
    let entity_ids: std::collections::BTreeSet<&str> =
        entities.iter().map(|entity| entity.id.as_str()).collect();
    let mut cycles = Vec::new();
    for entity in entities {
        let mut path = Vec::new();
        cycle_dfs(
            &entity.id,
            &entity.id,
            &mut path,
            live,
            supersedes_of,
            &entity_ids,
            &mut cycles,
        );
    }
    cycles
}

/// One DFS step of [`find_supersede_cycles`]: walk `start`'s
/// reachable `supersedes` edges; a step back to `start` closes a cycle
/// (`[start, ...path..., start]`), reported when `start` is the smallest
/// file-backed node of the cycle.
fn cycle_dfs(
    start: &str,
    current: &str,
    path: &mut Vec<String>,
    live: &std::collections::BTreeSet<String>,
    supersedes_of: &std::collections::BTreeMap<String, Vec<String>>,
    entity_ids: &std::collections::BTreeSet<&str>,
    cycles: &mut Vec<Vec<String>>,
) {
    let edges = supersedes_of.get(current).map_or(&[][..], Vec::as_slice);
    for next in edges {
        if next == start {
            // A cycle through `start`: `[start, ...path..., start]`.
            let mut cycle = vec![start.to_string()];
            cycle.extend(path.iter().cloned());
            cycle.push(start.to_string());
            let min_file_backed = cycle
                .iter()
                .filter(|id| entity_ids.contains(id.as_str()))
                .min();
            if min_file_backed.is_some_and(|min| min.as_str() == start) {
                cycles.push(cycle);
            }
            continue;
        }
        if path.contains(next) || !live.contains(next) {
            // A back edge to an ancestor, or an unresolvable target:
            // this walk cannot reach `start` through it.
            continue;
        }
        path.push(next.clone());
        cycle_dfs(start, next, path, live, supersedes_of, entity_ids, cycles);
        path.pop();
    }
}

/// Find non-self dependency cycles across the `blocked_by`/`blocks`
/// pair: the walk's edge set is the union of the two fields, so a cycle
/// is found whichever side declares it — `A.blocked_by: [B]` and
/// `B.blocks: [A]` express the same edge `A -> B` (A depends on B) —
/// and a hand-edited one-sided declaration is still walked. Self-edges
/// are skipped: a self-edge is the BLOCKED-SELF rule's report, never a
/// cycle. Each cycle is reported once, on the lexicographically smallest
/// file-backed node of the cycle (the entity that will report the
/// finding), like the supersedes walk.
fn find_blocked_cycles(
    entities: &[LinkEntity],
    live: &std::collections::BTreeSet<String>,
    blocked_by_of: &std::collections::BTreeMap<String, Vec<String>>,
    blocks_of: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<Vec<String>> {
    // The forward adjacency: an edge `a -> b` means `a` depends on `b`.
    // `blocked_by` declares it directly; `blocks` declares it from the
    // inverse side (`b.blocks: [a]`). Sorted and deduplicated so the two
    // declarations of one edge collapse into one walk step.
    let mut depends_on: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for (id, targets) in blocked_by_of {
        for target in targets {
            if target != id {
                depends_on
                    .entry(id.clone())
                    .or_default()
                    .push(target.clone());
            }
        }
    }
    for (id, targets) in blocks_of {
        for target in targets {
            if target != id {
                // `id` blocks `target`: `target` depends on `id`.
                depends_on
                    .entry(target.clone())
                    .or_default()
                    .push(id.clone());
            }
        }
    }
    for targets in depends_on.values_mut() {
        targets.sort();
        targets.dedup();
    }
    let entity_ids: std::collections::BTreeSet<&str> =
        entities.iter().map(|entity| entity.id.as_str()).collect();
    let mut cycles = Vec::new();
    for entity in entities {
        let mut path = Vec::new();
        cycle_dfs(
            &entity.id,
            &entity.id,
            &mut path,
            live,
            &depends_on,
            &entity_ids,
            &mut cycles,
        );
    }
    cycles
}

/// The SUPERSEDE-* and BLOCKED-* findings for one file-backed entity:
/// cycles (from the shared context), orphan ids (`supersedes` /
/// `superseded_by` / `related_issues` / `blocked_by` / `blocks` that
/// resolve to nothing — with a distinct message for deleted issues),
/// self-links/self-edges, `supersedes/superseded_by` asymmetry, and ADR
/// monotonicity. Severities come from the conformance config
/// (`supersede_cycle` / `supersede_orphan` / `supersede_self` /
/// `supersede_symmetry` / `supersede_adr` / `blocked_cycle` /
/// `blocked_orphan` / `blocked_self`; silent rules produce no finding).
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "one walker over the link-rule catalogue (RELISSUE through BLOCKED-ORPHAN); splitting would scatter the shared resolves/is_deleted closures"
)]
pub fn link_findings(
    links: &LinkLintContext,
    conformance: &ConformanceConfig,
    entity: &LinkEntity,
    trashed: &[String],
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let resolves = |id: &str| links.live.contains(id);
    let is_deleted = |id: &str| trashed.iter().any(|t| t == id);

    // SUPERSEDE-CYCLE: the cycles whose minimal file-backed node is
    // this entity (each cycle is reported exactly once).
    for cycle in &links.cycles {
        if cycle.first().is_some_and(|first| first == &entity.id)
            && let Some(severity) = conformance.supersede_cycle.as_lint_severity()
        {
            findings.push(Finding {
                rule: "SUPERSEDE-CYCLE".to_string(),
                severity,
                line: 0,
                column: 0,
                message: format!("supersedes cycle: {}", cycle.join(" -> ")),
            });
        }
    }

    // SUPERSEDE-SELF / SUPERSEDE-ORPHAN over the three id lists.
    for (field, ids) in [
        ("supersedes", &entity.supersedes),
        ("superseded_by", &entity.superseded_by),
        ("related_issues", &entity.related_issues),
    ] {
        for id in ids {
            if id == &entity.id {
                if let Some(severity) = conformance.supersede_self.as_lint_severity() {
                    findings.push(Finding {
                        rule: "SUPERSEDE-SELF".to_string(),
                        severity,
                        line: 0,
                        column: 0,
                        message: format!(
                            "{field}: {id} is a self-link: an entity may not relate to itself"
                        ),
                    });
                }
                continue;
            }
            if resolves(id) {
                continue;
            }
            if let Some(severity) = conformance.supersede_orphan.as_lint_severity() {
                let message = if is_deleted(id) {
                    format!(
                        "{field}: {id} references a deleted issue (in {}) \
                         — deleted issue refs stay dangling",
                        links.trash_archive
                    )
                } else {
                    format!("{field}: {id} does not resolve to any doc or issue in the vault")
                };
                findings.push(Finding {
                    rule: "SUPERSEDE-ORPHAN".to_string(),
                    severity,
                    line: 0,
                    column: 0,
                    message,
                });
            }
        }
    }

    // SUPERSEDE-SYMMETRY: A.supersedes:[B] requires B.superseded_by:[A]
    // and vice versa (checked against resolvable nodes only — orphan
    // ids are the ORPHAN rule's report).
    for id in &entity.supersedes {
        if !resolves(id) {
            continue;
        }
        let mirrored = links
            .superseded_by_of
            .get(id)
            .is_some_and(|list| list.iter().any(|entry| entry == &entity.id));
        if !mirrored && let Some(severity) = conformance.supersede_symmetry.as_lint_severity() {
            findings.push(Finding {
                rule: "SUPERSEDE-SYMMETRY".to_string(),
                severity,
                line: 0,
                column: 0,
                message: format!(
                    "supersedes: [{id}] is not mirrored: {id}.superseded_by does not list {}",
                    entity.id
                ),
            });
        }
    }
    for id in &entity.superseded_by {
        if !resolves(id) {
            continue;
        }
        let mirrored = links
            .supersedes_of
            .get(id)
            .is_some_and(|list| list.iter().any(|entry| entry == &entity.id));
        if !mirrored && let Some(severity) = conformance.supersede_symmetry.as_lint_severity() {
            findings.push(Finding {
                rule: "SUPERSEDE-SYMMETRY".to_string(),
                severity,
                line: 0,
                column: 0,
                message: format!(
                    "superseded_by: [{id}] is not mirrored: {id}.supersedes does not list {}",
                    entity.id
                ),
            });
        }
    }

    // SUPERSEDE-ADR: a superseding ADR doc must carry a HIGHER number
    // than every ADR it supersedes (both ends ADR docs).
    if let Some(source_adr) = entity.adr {
        for id in &entity.supersedes {
            if let Some(target_adr) = links.adr.get(id)
                && source_adr <= *target_adr
                && let Some(severity) = conformance.supersede_adr.as_lint_severity()
            {
                findings.push(Finding {
                    rule: "SUPERSEDE-ADR".to_string(),
                    severity,
                    line: 0,
                    column: 0,
                    message: format!(
                        "ADR monotonicity: ADR-{source_adr:04} cannot supersede \
                         ADR-{target_adr:04} (a superseding ADR must have a higher number)"
                    ),
                });
            }
        }
    }

    // BLOCKED-CYCLE: the non-self dependency cycles whose minimal
    // file-backed node is this entity (each cycle is reported exactly
    // once).
    for cycle in &links.blocked_cycles {
        if cycle.first().is_some_and(|first| first == &entity.id)
            && let Some(severity) = conformance.blocked_cycle.as_lint_severity()
        {
            findings.push(Finding {
                rule: "BLOCKED-CYCLE".to_string(),
                severity,
                line: 0,
                column: 0,
                message: format!("dependency cycle: {}", cycle.join(" -> ")),
            });
        }
    }

    // BLOCKED-SELF / BLOCKED-ORPHAN over the pair's two id lists.
    for (field, ids) in [
        ("blocked_by", &entity.blocked_by),
        ("blocks", &entity.blocks),
    ] {
        for id in ids {
            if id == &entity.id {
                if let Some(severity) = conformance.blocked_self.as_lint_severity() {
                    findings.push(Finding {
                        rule: "BLOCKED-SELF".to_string(),
                        severity,
                        line: 0,
                        column: 0,
                        message: format!(
                            "{field}: {id} is a self-edge: {}",
                            if field == "blocks" {
                                "an issue cannot block itself"
                            } else {
                                "an entity cannot depend on itself"
                            }
                        ),
                    });
                }
                continue;
            }
            if resolves(id) {
                continue;
            }
            if let Some(severity) = conformance.blocked_orphan.as_lint_severity() {
                let message = if is_deleted(id) {
                    format!(
                        "{field}: {id} references a deleted issue (in {}) \
                         — deleted issue refs stay dangling",
                        links.trash_archive
                    )
                } else {
                    format!("{field}: {id} does not resolve to any doc or issue in the vault")
                };
                findings.push(Finding {
                    rule: "BLOCKED-ORPHAN".to_string(),
                    severity,
                    line: 0,
                    column: 0,
                    message,
                });
            }
        }
    }
    findings
}

/// The unnumbered-ADR sentence: the lint finding and the doctor row share
/// one wording naming the file and the repair verb.
pub(crate) fn adr_unnumbered_message(display: &str) -> String {
    format!(
        "{display} is an adr document whose file name carries no ADR number — rename it \
         with nask doc rename to an ADR-NNNN-<slug>.md name"
    )
}

/// The ADR-IDENTITY findings for one docs-tree document: an `adr`-typed
/// document whose file name carries no ADR number, whose file-name number
/// and `adr` field disagree, and a number claimed by more than one
/// document (reported on every holder, naming every holder). Severity
/// comes from `conformance.adr_identity` (warn by default); silent
/// produces no finding.
#[must_use]
pub fn adr_identity_findings(
    links: &LinkLintContext,
    conformance: &ConformanceConfig,
    display: &str,
    doc_type: &str,
) -> Vec<Finding> {
    let Some(severity) = conformance.adr_identity.as_lint_severity() else {
        return Vec::new();
    };
    let Some(claim) = links.adr_claims.get(display) else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    if doc_type == "adr" {
        if claim.name_number.is_none() {
            findings.push(Finding {
                rule: "ADR-IDENTITY".to_string(),
                severity,
                line: 0,
                column: 0,
                message: adr_unnumbered_message(display),
            });
        }
        if let (Some(from_name), Some(from_field)) = (claim.name_number, claim.field_number)
            && from_name != from_field
        {
            findings.push(Finding {
                rule: "ADR-IDENTITY".to_string(),
                severity,
                line: 0,
                column: 0,
                message: format!(
                    "{display} {}",
                    crate::doc::adr_disagreement_message(from_name, from_field)
                ),
            });
        }
    }
    for number in claim.numbers() {
        let Some(holders) = links
            .adr_duplicates
            .get(&number)
            .filter(|holders| holders.len() > 1)
        else {
            continue;
        };
        findings.push(Finding {
            rule: "ADR-IDENTITY".to_string(),
            severity,
            line: 0,
            column: 0,
            message: format!(
                "ADR number {} is claimed by more than one document: {} — one document \
                 keeps the number; the others get a number no other document claims",
                crate::doc::adr_number_label(number),
                holders.join(", "),
            ),
        });
    }
    findings
}

/// Errors from lint orchestration: vault scans, layout collection,
/// markdown-file walks, archive scans, and per-file I/O. Lint *findings*
/// are never errors — they are reported in the `FileReport`; this type
/// covers only the machinery failures that abort a run.
#[derive(Debug, Error)]
pub enum LintError {
    /// The vault-wide wikilink scan failed.
    #[error("scan failed: {0}")]
    Scan(#[from] crate::graph::GraphError),
    /// Layout-findings collection failed.
    #[error("layout: {0}")]
    Layout(#[from] crate::issue::IssueError),
    /// The trash archive could not be read (deleted-issue detection).
    #[error("trash: {source}")]
    Trash {
        /// The underlying archive error.
        #[source]
        source: crate::issue::IssueError,
    },
    /// A markdown-file walk failed.
    #[error("index: {0}")]
    Index(#[from] crate::index::IndexError),
    /// An archive scan failed.
    #[error("archive: {0}")]
    Archive(#[from] crate::archive::ArchiveError),
    /// Reading a linted file failed.
    #[error("{path}: io error: {source}")]
    Io {
        /// The file that could not be read, vault-root-relative.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A caller-supplied target path resolves outside the vault.
    #[error("path {path} is outside the vault ({root})")]
    PathOutsideVault {
        /// The rejected path, as supplied.
        path: PathBuf,
        /// The vault root it must stay under.
        root: PathBuf,
    },
    /// A caller-supplied target path does not exist.
    #[error("path not found: {path}")]
    PathNotFound {
        /// The missing path, as supplied.
        path: PathBuf,
    },
    /// Loading the doc/issue schema failed.
    #[error("schema: {0}")]
    Schema(#[from] crate::doc::DocError),
    /// Loading a vault configuration block failed (`doc_sections:`,
    /// `lint.blocks:`).
    #[error("config: {0}")]
    Config(#[from] crate::vault::VaultError),
    /// The rumdl fix engine failed on a document.
    #[error("fix engine: {0}")]
    Fix(String),
    /// The vault `.rumdl.toml` exists but does not parse.
    #[error("{path}: {message}")]
    RuleConfig {
        /// The unparseable configuration file, vault-root-relative.
        path: PathBuf,
        /// The parse failure, as rendered by the TOML loader.
        message: String,
    },
}

/// Resolve caller-supplied lint/validate targets to the markdown files to
/// check: an empty list means every doc, issue and resolvable
/// `managed_paths:` register file (docs-tree Markdown, issues-tree
/// Markdown and the resolvable register paths, sorted and deduplicated);
/// an explicit list resolves each path against the vault root — a
/// directory recurses through its markdown files, a file passes through —
/// with containment and existence checked loudly.
///
/// One resolution seam for every lint surface: `nask lint
/// [paths]` and both `validate` faces cannot drift. Containment binds on
/// normalized canonical forms: canonicalization resolves
/// symlinks and `..`, the verbatim-prefix strip keeps a `\\?\`-
/// canonicalized side from failing `starts_with` on Windows, and a
/// nonexistent path falls back to its lexical form (which then fails the
/// directory/file checks or the containment test honestly).
///
/// # Errors
///
/// [`LintError::PathOutsideVault`] for a target outside the vault,
/// [`LintError::PathNotFound`] for a path that exists nowhere, and
/// [`LintError::Index`] when a directory walk fails.
pub fn resolve_targets(vault: &Vault, paths: &[PathBuf]) -> Result<Vec<PathBuf>, LintError> {
    if paths.is_empty() {
        let mut all = crate::index::markdown_files(vault, &vault.docs_dir())?;
        all.extend(crate::index::markdown_files(vault, &vault.issues_dir())?);
        all.extend(
            crate::target::resolvable_register_keys(vault)
                .into_iter()
                .map(|(key, _)| vault.root.join(key)),
        );
        all.sort();
        all.dedup();
        return Ok(all);
    }
    let root_canonical = crate::target::normalize_verbatim(
        &std::fs::canonicalize(&vault.root).unwrap_or_else(|_| vault.root.clone()),
    );
    let mut resolved = Vec::new();
    for path in paths {
        let absolute = if path.is_absolute() {
            path.clone()
        } else {
            vault.root.join(path)
        };
        let checked = crate::target::normalize_verbatim(
            &std::fs::canonicalize(&absolute).unwrap_or_else(|_| absolute.clone()),
        );
        if !checked.starts_with(&root_canonical) {
            return Err(LintError::PathOutsideVault {
                path: path.clone(),
                root: vault.root.clone(),
            });
        }
        if absolute.is_dir() {
            resolved.extend(crate::index::markdown_files(vault, &absolute)?);
        } else if absolute.is_file() {
            resolved.push(absolute);
        } else {
            return Err(LintError::PathNotFound { path: path.clone() });
        }
    }
    Ok(resolved)
}

/// Lint one file: markdown rules + embedded blocks + native checks.
/// Returns the per-file report (never fails on lint findings; I/O and
/// parse problems become findings or an error message).
///
/// The vault `.rumdl.toml` `exclude` globs gate the RUMDL MARKDOWN RULES
/// only: an excluded file yields no markdown findings
/// (mirroring the `rumdl check` prek hook), while nask-native checks and
/// embedded-block validation still run on it. Exclusion is a rumdl
/// statement about its own rule set, never a reason to hide vault
/// diagnostics (the RELTARGET class lives in the research tree).
///
/// # Errors
///
/// [`LintError::Io`] when the file cannot be read.
pub fn lint_file(input: &LintInput<'_>, path: &Path) -> Result<FileReport, LintError> {
    let text = std::fs::read_to_string(path).map_err(|source| LintError::Io {
        path: PathBuf::from(display_path(input.vault, path)),
        source,
    })?;
    let display = display_path(input.vault, path);
    let mut findings = if path_is_excluded(&vault_exclude_matchers(input.vault), input.vault, path)
    {
        Vec::new()
    } else {
        lint_markdown(&text, input.rules)
    };
    let blocks = validate_blocks_in_mode(&text, input.blocks_mode);
    findings.extend(native_findings(input, path, &text));
    findings.sort_by(|a, b| {
        (a.line, a.column, &a.rule, &a.message).cmp(&(b.line, b.column, &b.rule, &b.message))
    });
    Ok(FileReport {
        path: display,
        findings,
        blocks,
    })
}

/// Vault-relative display path (`docs/...`, `issues/...`) when the file
/// lives under the vault, else the path as given.
#[must_use]
pub fn display_path(vault: &Vault, path: &Path) -> String {
    crate::graph::vault_relative_path(vault, path)
}

/// The vault-wide context a lint run needs (the tuple returned by
/// [`lint_context`]): wikilink graph, issue type machine, layout
/// findings, all parsed issues, the effective trash-archive ids, and
/// the supersedes/related-issues link context.
pub type LintContextData = (
    std::sync::Arc<Graph>,
    Option<TypeMachine>,
    Vec<issue::LayoutFinding>,
    Vec<issue::Issue>,
    Vec<String>,
    LinkLintContext,
);

/// Collect the vault-wide context a lint run needs: the wikilink graph
/// (archive-aware — closed-archived issues are nodes), the type machine,
/// layout findings, all parsed issues, the effective trash-archive
/// ids, and the supersedes/related-issues link context.
///
/// # Errors
///
/// I/O errors while walking the vault.
pub fn lint_context(vault: &Vault) -> Result<LintContextData, LintError> {
    // The graph is read-surface input to advisory findings — the
    // version-keyed cache serves it.
    let cached = crate::graph::build_vault_graph_cached(vault)?;
    let graph = cached.graph;
    let machine = vault.type_machine().ok();
    let layout = issue::layout_findings(vault)?;
    let issues = live_issues(vault)?;
    let trashed = crate::archive::trash_effective_records(vault)
        .map_err(|source| LintError::Trash { source })?
        .into_iter()
        .map(|record| record.id)
        .collect();
    let links = link_lint_context(vault, &issues)?;
    Ok((graph, machine, layout, issues, trashed, links))
}

/// Collect the live parsed issues of the vault — the input
/// [`link_lint_context`] takes. Best-effort by design: unreadable files
/// and unparseable issues are skipped (they surface as PARSE findings in
/// [`lint_file`]), never aborting the vault-wide run.
///
/// # Errors
///
/// [`LintError::Index`] when the issues walk fails.
pub fn live_issues(vault: &Vault) -> Result<Vec<issue::Issue>, LintError> {
    Ok(crate::index::markdown_files(vault, &vault.issues_dir())?
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            issue::parse_issue(&crate::graph::vault_relative_path(vault, &path), &text).ok()
        })
        .collect())
}

/// Lint the JSONL archive (`issues/.archive/*.jsonl`): one
/// synthetic per-file report per archive file, with one `ARCHIVE` finding
/// per invalid line and per stale effective record (see
/// [`crate::archive::archive_findings`]). Archive lines are not markdown,
/// so they get their own rule id and the line number they appear on.
/// Empty when the vault has no archive files.
///
/// # Errors
///
/// I/O errors reading the archive files.
pub fn archive_reports(vault: &Vault) -> Result<Vec<FileReport>, LintError> {
    let findings = crate::archive::archive_findings(vault)?;
    let mut by_path: std::collections::BTreeMap<PathBuf, Vec<Finding>> =
        std::collections::BTreeMap::new();
    for finding in findings {
        by_path.entry(finding.path).or_default().push(Finding {
            rule: "ARCHIVE".to_string(),
            severity: Severity::Error,
            line: finding.line,
            column: 1,
            message: finding.detail,
        });
    }
    Ok(by_path
        .into_iter()
        .map(|(path, findings)| FileReport {
            path: display_path(vault, &path),
            findings,
            blocks: Vec::new(),
        })
        .collect())
}
