// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc conformance: the SECTIONS + FRONTMATTER rules checked by `nask
//! lint` and `nask doctor` against the per-type manifest of the
//! effective schema (`doc_types.<type>.sections` for the body skeleton,
//! `field_type` on field specs for frontmatter). The effective schema
//! is the built-in manifest (resources/schemas/default.yaml) with the
//! nask.yaml `doc_types:` overrides shallow-applied; a
//! deprecated `.nask/schema.yaml` on disk is read when present.
//!
//! Policy:
//!
//! - Missing required section = Error by default; the severity is
//!   configurable per rule in nask.yaml (`conformance:` block, values
//!   `error` | `warn` | `silent`).
//! - Missing optional section = no finding; empty required section =
//!   warning by default.
//! - Extra sections are allowed by default; `strict: true` flags
//!   undeclared headings at declared levels.
//! - Sections match by heading title (case-insensitive); a declared
//!   `pattern` (regex, case-insensitive) is authoritative for any kind
//!   — e.g. an ADR's `Option N:` repeatable blocks, or the changelog's
//!   `## [Unreleased]` heading, whose parsed title depends on whether
//!   reference-link definitions exist elsewhere in the document.
//! - FRONTMATTER validates declared field types (`field_type`) and
//!   declared closed value sets (`enum_values`).
//! - The FRONTMATTER YAML-syntax scan ([`frontmatter_yaml_findings`])
//!   flags duplicate keys (error by default), ambiguous bare scalars
//!   (YAML-1.1 bool/null words) and non-string mapping keys (warn by
//!   default); severities are `frontmatter_duplicate` /
//!   `frontmatter_style`.
//! - The `## Related` link rules (`RELISSUE` for the always-broken
//!   `issues/...` path form, `RELTARGET` for unresolvable or
//!   non-http(s) doc links) error by default; severities are
//!   `relissue` / `reltarget`.
//! - The supersedes/related-issues frontmatter rules
//!   (`SUPERSEDE-CYCLE` / `SUPERSEDE-ORPHAN` / `SUPERSEDE-SELF` /
//!   `SUPERSEDE-SYMMETRY` / `SUPERSEDE-ADR`) error by default except
//!   `SUPERSEDE-SYMMETRY` (warn — an asymmetric pair is a drift signal,
//!   not corruption); severities are `supersede_cycle` /
//!   `supersede_orphan` / `supersede_self` / `supersede_symmetry` /
//!   `supersede_adr`.
//! - The dependency-edge frontmatter rules (`BLOCKED-CYCLE` /
//!   `BLOCKED-ORPHAN` / `BLOCKED-SELF`) error by default; severities are
//!   `blocked_cycle` / `blocked_orphan` / `blocked_self`. Closed and
//!   archived targets resolve by design; only nonexistent or deleted
//!   targets are orphans.
//! - The details-block convention rule (`DETAILS`: a `<details>` block
//!   without `<summary>`) warns by default (renderers fall back to a
//!   default label); severity is `details_summary`. The structural
//!   DETAILS failures (unclosed block, stray `</details>`, unclosed
//!   summary) are hard errors, fixed like PARSE/BLOCK.
//! - The table-separator rule (`TABLE-SEPARATOR`: a GFM table delimiter
//!   cell with more than three hyphens, e.g. `|-----|`) errors by
//!   default; severity is `table_separator`. Over-long separators are
//!   also normalized to exactly `---` (alignment colons preserved) on
//!   doc writes — rumdl's compact formatter preserves them
//!   verbatim, so nask flags and fixes them itself.
//! - `doctor --fix` backfills missing required sections from the
//!   type's template skeleton ([`backfill_missing_sections`]) —
//!   skeleton-only: the required heading, never the template's
//!   placeholder prose (the no-template-prose default on the
//!   import/repair paths; blank-type creates still render the full
//!   template, unchanged).
//! - `doctor --fix --skeleton-only` additionally normalizes existing
//!   sections to skeleton-only ([`strip_template_prose`]): sections
//!   whose content is template-verbatim get their placeholder prose
//!   removed, headings kept, user content untouched.

use regex::RegexBuilder;
use serde_yaml::{Mapping, Value};

use crate::lint::Severity;
use crate::parse::{Heading, flat_headings};
use crate::schema::{DocSchema, SectionKind, SectionSpec};

/// Per-rule conformance severity, from the nask.yaml `conformance:`
/// block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleSeverity {
    /// Report as `Severity::Error`.
    Error,
    /// Report as `Severity::Warning`.
    Warn,
    /// Produce no finding.
    Silent,
}

impl RuleSeverity {
    /// The lint severity, or `None` when silent.
    #[must_use]
    pub const fn as_lint_severity(self) -> Option<Severity> {
        match self {
            Self::Error => Some(Severity::Error),
            Self::Warn => Some(Severity::Warning),
            Self::Silent => None,
        }
    }

    /// Parse the severity spelling: `error`, `warn` (or its legacy
    /// `warning` alias), or `silent`; `None` for anything else.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "silent" => Some(Self::Silent),
            _ => None,
        }
    }
}

/// The `conformance.writes` artifact policy of the write path: how a
/// mutation treats artifact findings (lint, schema, conformance).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConformanceWrites {
    /// Demote artifact findings to warnings on the success payload (the
    /// frictionless default).
    Report,
    /// Strict opt-in: newly introduced markdown findings and
    /// Error-severity conformance (and schema) findings reject the write.
    Block,
}

impl ConformanceWrites {
    /// Parse the config value (`report` | `block`). Unknown values yield
    /// `None` — the caller refuses loudly, never falling back silently.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "report" => Some(Self::Report),
            "block" => Some(Self::Block),
            _ => None,
        }
    }

    /// The wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Block => "block",
        }
    }
}

/// The conformance configuration. Defaults: SECTIONS/FRONTMATTER errors,
/// empty-section warnings, duplicate-key errors, style warnings,
/// RELISSUE/RELTARGET errors, extra sections allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConformanceConfig {
    /// Severity of missing-required-section (and strict-mode extra)
    /// findings. Default `Error`.
    pub sections: RuleSeverity,
    /// Severity of FRONTMATTER type-mismatch and out-of-set findings.
    /// Default `Error`.
    pub frontmatter: RuleSeverity,
    /// Severity of empty-required-section findings. Default `Warn`.
    pub empty_section: RuleSeverity,
    /// Severity of duplicate-frontmatter-key findings (the raw YAML scan:
    /// a duplicate key makes the mapping unparseable). Default `Error`.
    pub frontmatter_duplicate: RuleSeverity,
    /// Severity of frontmatter style findings — ambiguous bare scalars
    /// (YAML-1.1 bool/null words) and non-string mapping keys. Default
    /// `Warn`.
    pub frontmatter_style: RuleSeverity,
    /// Severity of RELISSUE findings — `## Related` markdown links
    /// targeting the always-broken `issues/...` path form. Default
    /// `Error`.
    pub relissue: RuleSeverity,
    /// Severity of RELTARGET findings — `## Related` doc links that do
    /// not resolve, or targets that are neither docs/ paths nor
    /// http(s):// URLs. Default `Error`.
    pub reltarget: RuleSeverity,
    /// Severity of SUPERSEDE-CYCLE findings — a `supersedes` cycle
    /// (the finding carries the path). Default `Error`.
    pub supersede_cycle: RuleSeverity,
    /// Severity of SUPERSEDE-ORPHAN findings — `supersedes` /
    /// `superseded_by` / `related_issues` ids that resolve to no doc
    /// or issue (a deleted-issue target gets a distinct message).
    /// Default `Error`.
    pub supersede_orphan: RuleSeverity,
    /// Severity of SUPERSEDE-SELF findings — an entity's own id in its
    /// `supersedes` / `superseded_by`. Default `Error`.
    pub supersede_self: RuleSeverity,
    /// Severity of SUPERSEDE-SYMMETRY findings — `A.supersedes:[B]`
    /// without `B.superseded_by:[A]` (or the reverse). Default `Warn`
    /// (an asymmetric pair is a drift signal, not corruption).
    pub supersede_symmetry: RuleSeverity,
    /// Severity of SUPERSEDE-ADR findings — a lower-numbered ADR
    /// superseding a higher-numbered one. Default `Error`.
    pub supersede_adr: RuleSeverity,
    /// Severity of BLOCKED-CYCLE findings — a non-self `blocked_by` /
    /// `blocks` cycle (the finding carries the path). Default `Error`.
    pub blocked_cycle: RuleSeverity,
    /// Severity of BLOCKED-ORPHAN findings — `blocked_by` / `blocks`
    /// ids that resolve to no doc or issue (a deleted-issue target gets
    /// a distinct message). Default `Error`.
    pub blocked_orphan: RuleSeverity,
    /// Severity of BLOCKED-SELF findings — an issue's own id in its
    /// `blocked_by` / `blocks` list. Default `Error`.
    pub blocked_self: RuleSeverity,
    /// Severity of DETAILS findings for a `<details>` block without a
    /// `<summary>` (renderers show a default label). Default `Warn`.
    /// The structural DETAILS failures (unclosed block, stray
    /// `</details>`, unclosed summary) are fixed errors, like
    /// PARSE/BLOCK.
    pub details_summary: RuleSeverity,
    /// Severity of TABLE-SEPARATOR findings — a GFM table delimiter
    /// cell with more than three hyphens (e.g. `|-----|`); the
    /// canonical delimiter is exactly `---`, alignment colons
    /// preserved (`:---`, `:---:`, `---:`). Default `Error` — over-long
    /// separators survive rumdl's compact formatter verbatim, so nask
    /// flags them and normalizes them on doc writes.
    pub table_separator: RuleSeverity,
    /// Severity of AMBIGUOUS-WIKILINK findings — a wikilink whose
    /// target's file stem matches more than one node (an ambiguous stem
    /// binds no node, so the link is also reported dangling). Default
    /// `Warn`.
    pub stem_ambiguity: RuleSeverity,
    /// Severity of SLUG-MISMATCH findings — the filename slug does not
    /// match the title-derived slug. Default `Warn`.
    pub slug_mismatch: RuleSeverity,
    /// Severity of MISSING-PROJECT findings — an issue is missing the
    /// `project` field when `projects:` is configured.
    /// Default `Error`.
    pub missing_project: RuleSeverity,
    /// Severity of UNKNOWN-PROJECT findings — the issue's `project`
    /// value is not in the configured `projects:` list.
    /// Default `Error`.
    pub unknown_project: RuleSeverity,
    /// Severity of SELF-LINK findings — a body link (wikilink or
    /// markdown) whose target resolves to its own source node
    /// Default `Silent`: the canonical vault shape keeps
    /// `## Related` populated via the doc's own stem link and the
    /// integrity READ report always identifies self-links — the lint
    /// rule is an opt-in (`link_self: warn|error`).
    pub link_self: RuleSeverity,
    /// When true, undeclared headings at declared levels are findings.
    pub strict: bool,
}

impl Default for ConformanceConfig {
    fn default() -> Self {
        Self {
            sections: RuleSeverity::Error,
            frontmatter: RuleSeverity::Error,
            empty_section: RuleSeverity::Warn,
            frontmatter_duplicate: RuleSeverity::Error,
            frontmatter_style: RuleSeverity::Warn,
            relissue: RuleSeverity::Error,
            reltarget: RuleSeverity::Error,
            supersede_cycle: RuleSeverity::Error,
            supersede_orphan: RuleSeverity::Error,
            supersede_self: RuleSeverity::Error,
            supersede_symmetry: RuleSeverity::Warn,
            supersede_adr: RuleSeverity::Error,
            blocked_cycle: RuleSeverity::Error,
            blocked_orphan: RuleSeverity::Error,
            blocked_self: RuleSeverity::Error,
            details_summary: RuleSeverity::Warn,
            table_separator: RuleSeverity::Error,
            stem_ambiguity: RuleSeverity::Warn,
            slug_mismatch: RuleSeverity::Warn,
            missing_project: RuleSeverity::Error,
            unknown_project: RuleSeverity::Error,
            link_self: RuleSeverity::Silent,
            strict: false,
        }
    }
}

impl ConformanceConfig {
    /// Parse the `conformance:` block of a nask.yaml document. A missing
    /// block (or malformed values) yields the defaults.
    #[must_use]
    pub fn load_from_config(text: &str) -> Self {
        let Ok(mapping): Result<Mapping, _> = serde_yaml::from_str(text) else {
            return Self::default();
        };
        let Some(block) = mapping
            .get(Value::String("conformance".to_string()))
            .and_then(Value::as_mapping)
        else {
            return Self::default();
        };
        let severity = |key: &str| {
            block
                .get(Value::String(key.to_string()))
                .and_then(Value::as_str)
                .and_then(RuleSeverity::parse)
        };
        Self {
            sections: severity("sections").unwrap_or(RuleSeverity::Error),
            frontmatter: severity("frontmatter").unwrap_or(RuleSeverity::Error),
            empty_section: severity("empty_section").unwrap_or(RuleSeverity::Warn),
            frontmatter_duplicate: severity("frontmatter_duplicate").unwrap_or(RuleSeverity::Error),
            frontmatter_style: severity("frontmatter_style").unwrap_or(RuleSeverity::Warn),
            relissue: severity("relissue").unwrap_or(RuleSeverity::Error),
            reltarget: severity("reltarget").unwrap_or(RuleSeverity::Error),
            supersede_cycle: severity("supersede_cycle").unwrap_or(RuleSeverity::Error),
            supersede_orphan: severity("supersede_orphan").unwrap_or(RuleSeverity::Error),
            supersede_self: severity("supersede_self").unwrap_or(RuleSeverity::Error),
            supersede_symmetry: severity("supersede_symmetry").unwrap_or(RuleSeverity::Warn),
            supersede_adr: severity("supersede_adr").unwrap_or(RuleSeverity::Error),
            blocked_cycle: severity("blocked_cycle").unwrap_or(RuleSeverity::Error),
            blocked_orphan: severity("blocked_orphan").unwrap_or(RuleSeverity::Error),
            blocked_self: severity("blocked_self").unwrap_or(RuleSeverity::Error),
            details_summary: severity("details_summary").unwrap_or(RuleSeverity::Warn),
            table_separator: severity("table_separator").unwrap_or(RuleSeverity::Error),
            stem_ambiguity: severity("stem_ambiguity").unwrap_or(RuleSeverity::Warn),
            slug_mismatch: severity("slug_mismatch").unwrap_or(RuleSeverity::Warn),
            missing_project: severity("missing_project").unwrap_or(RuleSeverity::Error),
            unknown_project: severity("unknown_project").unwrap_or(RuleSeverity::Error),
            link_self: severity("link_self").unwrap_or(RuleSeverity::Silent),
            strict: block
                .get(Value::String("strict".to_string()))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// One conformance finding (the lint/doctor face).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceFinding {
    /// `SECTIONS` or `FRONTMATTER`.
    pub rule: &'static str,
    /// Severity (never silent — silent rules produce no finding).
    pub severity: Severity,
    /// 1-based line; `0` when the finding covers the whole document.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

/// Whether a heading matches a section spec: the declared level must
/// match, and either the spec's `pattern` matches the heading title
/// (case-insensitive) or the titles are equal case-insensitively.
///
/// A pattern is authoritative when present, for every section kind — it
/// lets one spec match templated headings (`## [Unreleased]`, `Option
/// N:` blocks) without depending on how inline markup in the heading
/// parses elsewhere in the document.
fn section_matches(section: &SectionSpec, heading: &Heading) -> bool {
    if usize::from(heading.level) != usize::from(section.level) {
        return false;
    }
    if let Some(pattern) = &section.pattern {
        RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .is_ok_and(|re| re.is_match(&heading.title))
    } else {
        heading.title.eq_ignore_ascii_case(&section.name)
    }
}

/// The FRONTMATTER YAML-syntax findings for a document's raw frontmatter
/// block: duplicate keys, ambiguous bare scalars, and non-string keys.
///
/// Severities come from the conformance config (`frontmatter_duplicate`,
/// error by default; `frontmatter_style`, warn by default); a silent rule
/// produces no finding. The scan runs on the raw block text, so duplicate
/// keys are reported even though the mapping itself cannot parse.
#[must_use]
pub fn frontmatter_yaml_findings(
    config: &ConformanceConfig,
    text: &str,
) -> Vec<ConformanceFinding> {
    crate::parse::frontmatter_lints(text)
        .iter()
        .filter_map(|lint| frontmatter_finding(config, lint))
        .collect()
}

/// Convert one raw-text frontmatter lint into a FRONTMATTER finding with
/// the configured severity, or `None` when the rule is silent.
#[must_use]
pub fn frontmatter_finding(
    config: &ConformanceConfig,
    lint: &crate::parse::FrontmatterLint,
) -> Option<ConformanceFinding> {
    let (severity, message) = match lint.kind {
        crate::parse::FrontmatterLintKind::DuplicateKey => (
            config.frontmatter_duplicate.as_lint_severity()?,
            format!("duplicate frontmatter key `{}`", lint.text),
        ),
        crate::parse::FrontmatterLintKind::AmbiguousScalar => {
            let word = scalar_word(&lint.text);
            (
                config.frontmatter_style.as_lint_severity()?,
                format!(
                    "bare scalar `{}` parses as {word} — quote it to keep a string",
                    lint.text
                ),
            )
        }
        crate::parse::FrontmatterLintKind::NonStringKey => {
            let word = scalar_word(&lint.text);
            (
                config.frontmatter_style.as_lint_severity()?,
                format!(
                    "frontmatter key `{}` parses as {word}, not a string — quote it",
                    lint.text
                ),
            )
        }
    };
    Some(ConformanceFinding {
        rule: "FRONTMATTER",
        severity,
        line: lint.line,
        message,
    })
}

/// The YAML scalar kind a bare token parses as, for lint messages. Tokens
/// that `serde_yaml` reads as strings fall back to their YAML-1.1 reading —
/// that is exactly the ambiguity the lint warns about.
fn scalar_word(token: &str) -> &'static str {
    match serde_yaml::from_str::<Value>(token) {
        Ok(Value::Number(_)) => "a number",
        Ok(Value::Bool(_)) => "a bool",
        Ok(Value::Null) => "null",
        _ => "a bool (YAML 1.1)",
    }
}

/// Run the SECTIONS + FRONTMATTER conformance checks for `doc_type`
/// against `text` (a full document: frontmatter parsed separately).
///
/// Types without a manifest entry produce no findings. Issue files
/// (`doc_type == "issue"`) are skipped — the tracker owns their shape.
#[must_use]
pub fn check(
    schema: &DocSchema,
    config: &ConformanceConfig,
    doc_sections: &crate::doc_sections::DocSectionsConfig,
    doc_type: &str,
    frontmatter: &Mapping,
    text: &str,
) -> Vec<ConformanceFinding> {
    let Some(spec) = schema.doc_types.get(doc_type) else {
        return Vec::new();
    };
    check_spec(spec, config, doc_sections, doc_type, frontmatter, text)
}

/// Run the conformance rules (SECTIONS + FRONTMATTER) over an explicit
/// manifest spec. [`check`] looks the spec up by type; this variant
/// lets callers hand a synthesized spec — the issue spec built from the
/// fixed core plus the declared `issue_fields:`, which
/// the lint runs for issue files. The synthesized spec carries no
/// sections, so SECTIONS no-ops safely; the FRONTMATTER rule enforces
/// the declared user issue field types. `doc_type` feeds the strict
/// mode's tool-managed-section exemption (as in [`check`]).
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "single pass over SECTIONS + FRONTMATTER mirroring `check`; splitting would duplicate the finding-shaping glue"
)]
pub fn check_spec(
    spec: &crate::schema::DocType,
    config: &ConformanceConfig,
    doc_sections: &crate::doc_sections::DocSectionsConfig,
    doc_type: &str,
    frontmatter: &Mapping,
    text: &str,
) -> Vec<ConformanceFinding> {
    let mut findings = Vec::new();
    let body = crate::parse::Document::parse(text)
        .map(|doc| doc.body)
        .unwrap_or_default();
    let body_offset = text.len() - body.len();
    let headings = crate::fold::span_scoped_flat_headings(&body);
    let line_of = |offset: usize| {
        let full = body_offset + offset.min(body.len());
        text[..full.min(text.len())]
            .bytes()
            .filter(|b| *b == b'\n')
            .count()
            + 1
    };

    // SECTIONS: required/optional/repeatable + strict extras.
    for section in &spec.sections {
        let matches: Vec<&Heading> = headings
            .iter()
            .filter(|heading| section_matches(section, heading))
            .collect();
        match section.kind {
            SectionKind::Required => {
                if matches.is_empty() {
                    if let Some(severity) = config.sections.as_lint_severity() {
                        findings.push(ConformanceFinding {
                            rule: "SECTIONS",
                            severity,
                            line: 0,
                            message: format!("missing required section: `{}`", section.name),
                        });
                    }
                } else if let Some(severity) = config.empty_section.as_lint_severity()
                    && is_empty_section(&body, matches[0])
                {
                    findings.push(ConformanceFinding {
                        rule: "SECTIONS",
                        severity,
                        line: line_of(matches[0].start),
                        message: format!("required section `{}` is empty", section.name),
                    });
                }
            }
            SectionKind::Optional => {}
            SectionKind::Repeatable => {
                let count = matches.len();
                let min = section.min.unwrap_or(0);
                let max = section.max.unwrap_or(usize::MAX);
                if count < min {
                    if let Some(severity) = config.sections.as_lint_severity() {
                        findings.push(ConformanceFinding {
                            rule: "SECTIONS",
                            severity,
                            line: 0,
                            message: format!(
                                "repeatable section `{}` needs at least {min} occurrence(s), found {count}",
                                section.name
                            ),
                        });
                    }
                } else if count > max
                    && let Some(severity) = config.sections.as_lint_severity()
                {
                    findings.push(ConformanceFinding {
                        rule: "SECTIONS",
                        severity,
                        line: 0,
                        message: format!(
                            "repeatable section `{}` allows at most {max} occurrence(s), found {count}",
                            section.name
                        ),
                    });
                }
            }
        }
    }

    // Strict mode: undeclared headings at declared levels are findings.
    // Tool-managed sections are exempt when the `doc_sections:` config
    // enables them for the type — `## History` (auto-appended on
    // writes), `## Table of Contents` (auto-inserted), `## Comments`
    // (threaded), `## Related` (managed) — they are tool-managed, not
    // authoring extras. A disabled section is author-written and is
    // flagged like any other undeclared heading.
    if config.strict
        && let Some(severity) = config.sections.as_lint_severity()
    {
        let declared_levels: Vec<usize> =
            spec.sections.iter().map(|s| usize::from(s.level)).collect();
        let declared: Vec<&SectionSpec> = spec.sections.iter().collect();
        let managed = |heading: &Heading| {
            heading.level == 2
                && match heading.title.to_ascii_lowercase().as_str() {
                    "history" => {
                        doc_sections.enabled(doc_type, crate::doc_sections::Section::History)
                    }
                    "table of contents" => {
                        doc_sections.enabled(doc_type, crate::doc_sections::Section::Toc)
                    }
                    "comments" => {
                        doc_sections.enabled(doc_type, crate::doc_sections::Section::Comments)
                    }
                    "related" => {
                        doc_sections.enabled(doc_type, crate::doc_sections::Section::Related)
                    }
                    _ => false,
                }
        };
        for heading in &headings {
            if !declared_levels.contains(&usize::from(heading.level)) {
                continue;
            }
            if managed(heading) {
                continue;
            }
            let covered = declared.iter().any(|section| {
                usize::from(heading.level) == usize::from(section.level)
                    && section_matches(section, heading)
            });
            if !covered {
                findings.push(ConformanceFinding {
                    rule: "SECTIONS",
                    severity,
                    line: line_of(heading.start),
                    message: format!(
                        "extra section `{}` (strict mode; allowed by default)",
                        heading.title
                    ),
                });
            }
        }
    }

    // FRONTMATTER: declared field types and closed value sets.
    if let Some(severity) = config.frontmatter.as_lint_severity() {
        for (name, field) in &spec.fields {
            let Some(value) = frontmatter.get(Value::String(name.clone())) else {
                continue;
            };
            if let Some(expected) = field.field_type
                && !value_matches_type(value, expected)
            {
                findings.push(ConformanceFinding {
                    rule: "FRONTMATTER",
                    severity,
                    line: 0,
                    message: format!(
                        "frontmatter field `{name}` must be a {expected}, found {}",
                        scalar_kind(value)
                    ),
                });
                continue;
            }
            // A declared value set constrains the field to one of its
            // (string) members: a non-string value is a type mismatch, a
            // string outside the set a value mismatch.
            if let Some(allowed) = &field.enum_values
                && !value_matches_enum(value, allowed)
            {
                findings.push(ConformanceFinding {
                    rule: "FRONTMATTER",
                    severity,
                    line: 0,
                    message: match value.as_str() {
                        Some(text) => format!(
                            "frontmatter field `{name}` must be one of: {} (found `{text}`)",
                            allowed.join(", ")
                        ),
                        None => format!(
                            "frontmatter field `{name}` must be a string, found {}",
                            scalar_kind(value)
                        ),
                    },
                });
            }
        }
    }

    findings
}

/// Whether a frontmatter value satisfies a declared `field_type`
/// constraint — the FRONTMATTER rule's check, shared with the issue
/// `--field` write path.
#[must_use]
pub fn value_matches_type(value: &Value, expected: crate::schema::FieldType) -> bool {
    match expected {
        crate::schema::FieldType::String => value.is_string(),
        crate::schema::FieldType::Int => value.is_i64() || value.is_u64(),
        crate::schema::FieldType::Bool => value.is_bool(),
        crate::schema::FieldType::List => value.is_sequence(),
        crate::schema::FieldType::Map => value.is_mapping(),
    }
}

/// Whether a frontmatter value satisfies a declared closed value set —
/// the FRONTMATTER rule's check, shared with the write-time `--field`
/// seams (the issue create/update gate and the doc create loop). A value
/// satisfies the set only as a member string; a non-string value is
/// never a member. The set is never empty here (refused at parse).
#[must_use]
pub fn value_matches_enum(value: &Value, allowed: &[String]) -> bool {
    value
        .as_str()
        .is_some_and(|text| allowed.iter().any(|member| member == text))
}

/// Whether a section carries no content at all: nothing but whitespace
/// between the heading line and the next heading (or the section end).
fn is_empty_section(body: &str, heading: &Heading) -> bool {
    let line_end = body[heading.start..]
        .find('\n')
        .map_or(heading.end, |offset| heading.start + offset + 1);
    body[line_end..heading.end].trim().is_empty()
}

/// The YAML kind of a value, for FRONTMATTER messages (and the issue
/// `--field` error path).
pub(crate) const fn scalar_kind(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "a string",
        Value::Number(_) => "a number",
        Value::Bool(_) => "a boolean",
        Value::Sequence(_) => "a list",
        Value::Mapping(_) => "a mapping",
        Value::Null => "null",
        Value::Tagged(_) => "a tagged value",
    }
}

/// Whether `doc` is missing at least one required section declared in the
/// manifest (the `--fix` backfill trigger). `None` when the type has no
/// manifest or the doc does not parse.
#[must_use]
pub fn backfill_candidate(schema: &DocSchema, doc_type: &str, doc: &str) -> bool {
    let Some(spec) = schema.doc_types.get(doc_type) else {
        return false;
    };
    if !spec
        .sections
        .iter()
        .any(|s| s.kind == SectionKind::Required)
    {
        return false;
    }
    let Ok(parsed) = crate::parse::Document::parse(doc) else {
        return false;
    };
    let headings = flat_headings(&parsed.body);
    spec.sections.iter().any(|s| {
        s.kind == SectionKind::Required
            && !headings.iter().any(|heading| section_matches(s, heading))
    })
}

/// The manifest's required sections that `text` does not carry, as their
/// declared names in declaration order. `text` is document text: a
/// frontmatter block is tolerated and ignored.
///
/// This is the create preflight's question — "can this body satisfy the
/// manifest?" — over the SAME heading matcher the SECTIONS rule uses, so
/// the refusal and the lint finding cannot disagree.
#[must_use]
pub fn missing_required_sections(spec: &crate::schema::DocType, text: &str) -> Vec<String> {
    let body = crate::parse::Document::parse(text)
        .map_or_else(|_| text.to_string(), |document| document.body);
    let headings = flat_headings(&body);
    spec.sections
        .iter()
        .filter(|section| section.kind == SectionKind::Required)
        .filter(|section| {
            !headings
                .iter()
                .any(|heading| section_matches(section, heading))
        })
        .map(|section| section.name.clone())
        .collect()
}

/// Backfill the missing *required* sections of `doc` from the type's
/// template skeleton: every required section declared in the manifest
/// that the doc body lacks is inserted in template order before
/// `## Related` (or `## History`, or the end). Returns `None` when
/// nothing is missing.
///
/// Skeleton-only (the no-template-prose default): the inserted block is
/// the section HEADING (rendered with the doc's frontmatter values), not
/// the template's placeholder prose — imported/backfilled docs get
/// structure without boilerplate. Blank-type creates render the full
/// template, unchanged.
#[must_use]
pub fn backfill_missing_sections(
    schema: &DocSchema,
    doc_type: &str,
    doc: &str,
    template: &str,
) -> Option<String> {
    let spec = schema.doc_types.get(doc_type)?;
    let required: Vec<&SectionSpec> = spec
        .sections
        .iter()
        .filter(|s| s.kind == SectionKind::Required)
        .collect();
    if required.is_empty() {
        return None;
    }
    let parsed = crate::parse::Document::parse(doc).ok()?;
    let body = &parsed.body;
    // Heading offsets are body-relative; the full doc has the frontmatter
    // block before the body.
    let body_offset = doc.len() - body.len();
    let headings = flat_headings(body);
    let missing: Vec<&&SectionSpec> = required
        .iter()
        .filter(|s| !headings.iter().any(|h| section_matches(s, h)))
        .collect();
    if missing.is_empty() {
        return None;
    }

    // Extract each missing section's heading from the rendered template.
    let ctx = parsed.frontmatter.clone().unwrap_or_default();
    let rendered = crate::template::render(template, &ctx).ok()?;
    let (_, template_body) = match crate::template::split_frontmatter(&rendered) {
        Ok(Some((_, body))) => ("", body),
        Ok(None) => ("", rendered.as_str()),
        Err(_) => return None,
    };
    let template_headings = flat_headings(template_body);
    let mut sections = Vec::new();
    for spec in missing {
        let Some(heading) = template_headings.iter().find(|h| section_matches(spec, h)) else {
            continue;
        };
        // Skeleton-only: the heading line alone. The template's section
        // content (placeholder prose, comment stubs, example tables) is
        // deliberately not copied.
        let heading_end = template_body[heading.start..]
            .find('\n')
            .map_or(template_body.len(), |offset| heading.start + offset + 1);
        sections.push(
            template_body[heading.start..heading_end]
                .trim_end()
                .to_string(),
        );
    }
    if sections.is_empty() {
        return None;
    }
    let insertion = sections.join("\n\n");

    // Insert before ## Related (the canonical tail), else ## History,
    // else at the end.
    let related = headings
        .iter()
        .find(|h| h.level >= 2 && h.title.eq_ignore_ascii_case("Related"));
    let history = headings
        .iter()
        .find(|h| h.level >= 2 && h.title.eq_ignore_ascii_case("History"));
    let anchor = related.or(history);
    let Some(anchor) = anchor else {
        let mut out = doc.trim_end().to_string();
        out.push_str("\n\n");
        out.push_str(&insertion);
        out.push('\n');
        return Some(out);
    };
    let insert_at = body_offset + anchor.start;
    let mut out = String::with_capacity(doc.len() + insertion.len() + 8);
    out.push_str(doc[..insert_at].trim_end());
    out.push_str("\n\n");
    out.push_str(&insertion);
    out.push_str("\n\n");
    out.push_str(&doc[insert_at..]);
    Some(out)
}

/// The result of stripping template-verbatim prose from a document
/// ([`strip_template_prose`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct TemplateProseStrip {
    /// The rewritten document text: frontmatter and every non-template
    /// byte are preserved; the removed spans become a single blank line.
    pub text: String,
    /// Titles of the sections whose template-verbatim content was
    /// removed, in document order.
    pub sections: Vec<String>,
    /// Total lines removed across all stripped sections (evidence
    /// counter).
    pub lines_removed: usize,
}

/// The byte offset where a heading's content starts (just past its
/// heading line) within `body`.
fn heading_content_start(body: &str, heading: &Heading) -> usize {
    body[heading.start..]
        .find('\n')
        .map_or(heading.end, |offset| heading.start + offset + 1)
}

/// Normalize a doc's sections to skeleton-only: for every declared
/// section whose content begins with the rendered template section
/// VERBATIM, remove that template span (heading kept, user content
/// untouched). Returns `None` when the doc carries no template-verbatim
/// residue.
///
/// This is the cleanup half of the no-template-prose policy: the
/// a mass backfill injected full template sections
/// (placeholder prose included) into imported docs; this pass strips
/// exactly the template bytes back out. Managed sections (`## Related`,
/// `## History`, `## Comments`, `## Table of Contents`) are never
/// touched — their content is tool-owned. A section whose content
/// diverges from the template (even partially) is left alone: the
/// removal is an exact prefix match, so user content can never be
/// removed.
///
/// The template is rendered with the doc's frontmatter values (the same
/// context the backfill used), so a changed title/date fails the match
/// and the content stays.
#[must_use]
pub fn strip_template_prose(
    schema: &DocSchema,
    doc_type: &str,
    doc: &str,
    template: &str,
) -> Option<TemplateProseStrip> {
    let spec = schema.doc_types.get(doc_type)?;
    let parsed = crate::parse::Document::parse(doc).ok()?;
    let body = parsed.body.clone();
    let headings = flat_headings(&body);
    if headings.is_empty() {
        return None;
    }
    let ctx = parsed.frontmatter.unwrap_or_default();
    let rendered = crate::template::render(template, &ctx).ok()?;
    let template_body = match crate::template::split_frontmatter(&rendered) {
        Ok(Some((_, body))) => body.to_string(),
        Ok(None) => rendered.clone(),
        Err(_) => return None,
    };
    let template_headings = flat_headings(&template_body);

    // The removal span per matched section: from the content start (just
    // past the doc heading line) through the first non-whitespace byte
    // after the template block — or through the section end when only
    // template content (plus whitespace) followed. The span is replaced
    // by a single newline, so the heading keeps exactly one blank line
    // before whatever follows.
    let mut spans: Vec<(usize, usize, String)> = Vec::new();
    for heading in &headings {
        if heading.level == 2
            && matches!(
                heading.title.to_ascii_lowercase().as_str(),
                "related" | "history" | "comments" | "table of contents"
            )
        {
            continue;
        }
        let Some(section) = spec
            .sections
            .iter()
            .find(|section| section_matches(section, heading))
        else {
            continue;
        };
        let Some(template_heading) = template_headings
            .iter()
            .find(|candidate| section_matches(section, candidate))
        else {
            continue;
        };
        let template_end = template_headings
            .iter()
            .find(|h| h.start > template_heading.start && h.level <= template_heading.level)
            .map_or(template_body.len(), |h| h.start);
        let template_content = template_body
            [heading_content_start(&template_body, template_heading)..template_end]
            .trim();
        if template_content.is_empty() {
            continue;
        }
        // The doc's own section content (after its heading line).
        let content_start = heading_content_start(&body, heading);
        let content = &body[content_start..heading.end];
        let lead = content.len() - content.trim_start().len();
        let candidate = &content[lead..];
        if !candidate.starts_with(template_content) {
            continue;
        }
        let after = &candidate[template_content.len()..];
        // The template block must end on a line boundary — never chop a
        // user line that merely begins with the template text.
        if !(after.is_empty() || after.starts_with('\n')) {
            continue;
        }
        let template_end_in_doc = content_start + lead + template_content.len();
        let remainder = &body[template_end_in_doc..heading.end];
        let span_end = if remainder.trim().is_empty() {
            heading.end
        } else {
            template_end_in_doc + (remainder.len() - remainder.trim_start().len())
        };
        spans.push((content_start, span_end, heading.title.clone()));
    }
    if spans.is_empty() {
        return None;
    }

    // Outer spans win: a nested (child) match inside an already-removed
    // parent block has nothing left to strip.
    spans.sort_by_key(|(start, _, _)| *start);
    let mut kept: Vec<(usize, usize, String)> = Vec::new();
    for span in spans {
        if kept
            .iter()
            .any(|(start, end, _)| span.0 >= *start && span.1 <= *end)
        {
            continue;
        }
        kept.push(span);
    }

    // Apply in reverse byte order so earlier offsets stay valid.
    let body_offset = doc.len() - body.len();
    let mut out = doc.to_string();
    let mut lines_removed = 0usize;
    for (start, end, _) in kept.iter().rev() {
        let (abs_start, abs_end) = (body_offset + start, body_offset + end);
        lines_removed += doc[abs_start..abs_end].matches('\n').count();
        out.replace_range(abs_start..abs_end, "\n");
    }
    let sections = kept.iter().map(|(_, _, title)| title.clone()).collect();
    Some(TemplateProseStrip {
        text: out,
        sections,
        lines_removed,
    })
}
