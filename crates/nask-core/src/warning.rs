// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The write-warning contract: artifact findings a successful mutation
//! demotes to a structured `warnings` array on its payload.
//!
//! A warning mirrors the finding vocabulary `validate` emits (the rule
//! id, the faithful severity, the finding message) so an agent can
//! dedupe across surfaces, and carries the repair token mapped from the
//! finding's class. Warnings never block and never trigger a silent
//! repair; the payload is bounded (a cap plus a count and a truncation
//! flag), with the uncapped canonical report left to `validate`.

use std::path::Path;

use serde::Serialize;

/// Cap on serialized warnings per payload; the payload carries the
/// pre-truncation count and the truncation flag alongside.
pub const WARNINGS_CAP: usize = 20;

/// The severity of one warning, faithful to the `validate` report: an
/// `error` in a success payload is non-blocking by contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WarningSeverity {
    /// A rule violation (`validate` severity error).
    Error,
    /// A hygiene finding (`validate` severity warning).
    Warning,
}

impl WarningSeverity {
    /// The wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// The repair token of one warning — the closed four-command
/// vocabulary: `doctor_fix | fmt | edit | manual`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningFix {
    /// `vault doctor fix` backfills the finding's class.
    DoctorFix,
    /// `vault fmt` normalizes the finding's class.
    Fmt,
    /// An element-op edit repairs the finding.
    Edit,
    /// The repair is a manual content decision.
    Manual,
}

impl WarningFix {
    /// The wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DoctorFix => "doctor_fix",
            Self::Fmt => "fmt",
            Self::Edit => "edit",
            Self::Manual => "manual",
        }
    }

    /// The repair token of a finding rule: the class-to-command map.
    /// Findings a rule fixer normalizes map to `fmt`; findings the
    /// section/layout machinery backfills map to `doctor_fix`; findings
    /// an element op repairs map to `edit`; everything else is a manual
    /// content decision.
    #[must_use]
    pub fn for_rule(rule: &str) -> Self {
        if rule.starts_with("MD") {
            return Self::Fmt;
        }
        match rule {
            "TABLE-SEPARATOR" | "FRONTMATTER" => Self::Fmt,
            "SECTIONS" | "LAYOUT" | "ARCHIVE" | "GITIGNORE" => Self::DoctorFix,
            "SCHEMA" | "WIKILINK" | "MARKDOWN-LINK" | "AMBIGUOUS-WIKILINK" | "SELF-LINK"
            | "RELISSUE" | "RELTARGET" | "RELATED" | "HISTORY" | "COMMENTS" | "VALUE" | "TYPE"
            | "SUBTASKS" | "HIERARCHY" | "UNKNOWN-PROJECT" | "MISSING-PROJECT" | "BODY"
            | "SUPERSEDE-CYCLE" | "SUPERSEDE-SELF" | "SUPERSEDE-ORPHAN" | "SUPERSEDE-SYMMETRY"
            | "SUPERSEDE-ADR" | "BLOCKED-CYCLE" | "BLOCKED-SELF" | "BLOCKED-ORPHAN" => Self::Edit,
            _ => Self::Manual,
        }
    }
}

/// One non-blocking artifact finding on a success payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Warning {
    /// The finding's rule id (`MD0xx` or a native rule id) — the same
    /// vocabulary `validate` emits.
    pub rule: String,
    /// The finding's severity, faithful to `validate`.
    pub severity: WarningSeverity,
    /// Vault-relative display path of the finding's file.
    pub path: String,
    /// 1-based line; `0` for a document-level finding.
    pub line: usize,
    /// 1-based column; `0` when unknown or whole-line.
    pub column: usize,
    /// The exact finding message `validate` produces.
    pub message: String,
    /// The repair token mapped from the finding's class.
    pub fix: WarningFix,
}

impl Warning {
    /// Build one warning; `fix` derives from the rule.
    #[must_use]
    pub fn new(
        rule: impl Into<String>,
        severity: WarningSeverity,
        path: impl Into<String>,
        line: usize,
        column: usize,
        message: impl Into<String>,
    ) -> Self {
        let rule = rule.into();
        Self {
            fix: WarningFix::for_rule(&rule),
            rule,
            severity,
            path: path.into(),
            line,
            column,
            message: message.into(),
        }
    }

    /// Convert one lint finding into a warning.
    #[must_use]
    pub fn from_finding(finding: &crate::lint::Finding, path: &str) -> Self {
        Self::new(
            finding.rule.clone(),
            match finding.severity {
                crate::lint::Severity::Error => WarningSeverity::Error,
                crate::lint::Severity::Warning => WarningSeverity::Warning,
            },
            path,
            finding.line,
            finding.column,
            finding.message.clone(),
        )
    }
}

/// An uncapped warning list with its payload companions applied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BoundedWarnings {
    /// At most [`WARNINGS_CAP`] entries.
    pub warnings: Vec<Warning>,
    /// Total before truncation.
    pub count: usize,
    /// Whether the cap truncated the list.
    pub truncated: bool,
}

impl BoundedWarnings {
    /// Bound an uncapped list: keep the first [`WARNINGS_CAP`] entries
    /// and record the pre-truncation count.
    #[must_use]
    pub fn new(mut warnings: Vec<Warning>) -> Self {
        let count = warnings.len();
        warnings.truncate(WARNINGS_CAP);
        Self {
            truncated: count > warnings.len(),
            warnings,
            count,
        }
    }

    /// Prepend one warning ahead of the current set, keeping the cap and
    /// the count companions consistent (the head of the list wins the
    /// slots).
    pub fn prepend(&mut self, warning: Warning) {
        self.warnings.insert(0, warning);
        self.count += 1;
        self.warnings.truncate(WARNINGS_CAP);
        self.truncated = self.count > WARNINGS_CAP;
    }
}

/// `skip_serializing_if` helper for the `warnings_count` companion: an
/// absent count reads as zero, and an empty warning set omits all three
/// fields (list payloads stay byte-stable).
#[must_use]
pub const fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// `skip_serializing_if` helper for `warnings_truncated`: an absent flag
/// reads as false.
#[must_use]
pub const fn is_false(value: &bool) -> bool {
    !*value
}

/// The cheap-set artifact findings of one text, as warnings: schema
/// violations, conformance findings, and the markdown rules — no graph,
/// no vault scan. Best-effort: an unreadable config or schema yields the
/// warnings computable so far (warnings must never block a write).
#[must_use]
pub fn cheap_warnings(vault: &crate::vault::Vault, path: &Path, text: &str) -> Vec<Warning> {
    let display = crate::graph::vault_relative_path(vault, path);
    let Ok(document) = crate::parse::Document::parse(text) else {
        return Vec::new();
    };
    let empty = serde_yaml::Mapping::new();
    let frontmatter = document.frontmatter.as_ref().unwrap_or(&empty);
    let declared = frontmatter
        .get(serde_yaml::Value::String("type".to_string()))
        .and_then(serde_yaml::Value::as_str);
    let is_issue = crate::target::normalize_verbatim(path)
        .starts_with(crate::target::normalize_verbatim(&vault.issues_dir()));
    let register = crate::target::RegisterSnapshot::load(vault);
    let registered_type = register.declared_type(vault, path);
    let doc_type = if is_issue {
        "issue".to_string()
    } else if let Some(declared_type) = registered_type {
        declared_type.to_string()
    } else {
        declared.unwrap_or("doc").to_string()
    };
    // A registered file is validated against the derived `{type, title}`
    // view: its declared type from the register entry, its title from the
    // first body heading and then the file stem.
    let registered_view = registered_type
        .map(|declared_type| crate::doc::registered_doc_view(path, &document.body, declared_type));

    let mut warnings = Vec::new();
    if let Ok(schema) = crate::doc::load_schema(vault) {
        let validation_frontmatter = match &registered_view {
            Some(view) => &view.frontmatter,
            None => frontmatter,
        };
        for error in crate::schema::validate_doc_errors(&schema, &doc_type, validation_frontmatter)
        {
            warnings.push(Warning::new(
                "SCHEMA",
                WarningSeverity::Error,
                display.as_str(),
                0,
                0,
                error.to_string(),
            ));
        }
        let config = vault.conformance_config();
        let doc_sections = vault.doc_sections_config().unwrap_or_default();
        let spec = if is_issue {
            Some(crate::schema::issue_spec_with(&schema.issue_fields))
        } else {
            schema.doc_types.get(&doc_type).cloned()
        };
        if let Some(spec) = spec {
            let scope = match &registered_view {
                Some(view) => crate::conformance::SpecScope {
                    title: view.title_context(),
                    owns_managed_sections: false,
                },
                None => crate::conformance::SpecScope::docs_tree(validation_frontmatter),
            };
            for finding in crate::conformance::check_spec_with(
                &spec,
                &config,
                &doc_sections,
                &doc_type,
                validation_frontmatter,
                text,
                scope,
            ) {
                warnings.push(Warning::new(
                    finding.rule.to_string(),
                    match finding.severity {
                        crate::lint::Severity::Error => WarningSeverity::Error,
                        crate::lint::Severity::Warning => WarningSeverity::Warning,
                    },
                    display.as_str(),
                    finding.line,
                    0,
                    finding.message,
                ));
            }
        }
        let rules = crate::lint::vault_markdown_rules(vault);
        // A registered target owns no managed `## Comments` span, so its
        // authored headings stay ordinary content for the markdown rules.
        let markdown_findings = if registered_view.is_some() {
            crate::lint::lint_markdown_scoped(text, &rules, crate::edit_ops::SpanOwnership::Unowned)
        } else {
            crate::lint::lint_markdown(text, &rules)
        };
        for finding in markdown_findings {
            warnings.push(Warning::from_finding(&finding, display.as_str()));
        }
    }
    warnings
}

/// The opted-in whole-container body write's warning: it names the
/// section headings the replacement removed (or states the container
/// replacement when none were present). `None` when the body did not
/// change.
#[must_use]
pub fn body_replace_warning(path: &str, before_body: &str, after_body: &str) -> Option<Warning> {
    if before_body == after_body {
        return None;
    }
    let titles = |body: &str| -> Vec<String> {
        crate::parse::flat_headings(body)
            .into_iter()
            .filter(|heading| heading.level >= 2)
            .map(|heading| heading.title)
            .collect()
    };
    let before = titles(before_body);
    let after = titles(after_body);
    let removed: Vec<String> = before
        .into_iter()
        .filter(|title| !after.contains(title))
        .collect();
    let message = if removed.is_empty() {
        "the whole-container body write replaced the description".to_string()
    } else {
        format!(
            "the whole-container body write replaced the description's section(s): {}",
            removed.join(", ")
        )
    };
    Some(Warning::new(
        "BODY",
        WarningSeverity::Warning,
        path,
        0,
        0,
        message,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)] // tests unwrap freely

    use super::{
        BoundedWarnings, WARNINGS_CAP, WarningFix, WarningSeverity, body_replace_warning,
        cheap_warnings,
    };

    fn warning(rule: &str) -> super::Warning {
        super::Warning::new(rule, WarningSeverity::Warning, "docs/x.md", 1, 1, "message")
    }

    #[test]
    fn the_set_bounds_at_the_cap_with_the_count_companion() {
        let bounded = BoundedWarnings::new(
            (0..=WARNINGS_CAP)
                .map(|index| warning(&format!("R{index}")))
                .collect(),
        );
        assert_eq!(bounded.warnings.len(), WARNINGS_CAP);
        assert_eq!(bounded.count, WARNINGS_CAP + 1);
        assert!(bounded.truncated);
    }

    #[test]
    fn a_small_set_is_not_truncated() {
        let bounded = BoundedWarnings::new(vec![warning("MD022")]);
        assert_eq!(bounded.warnings.len(), 1);
        assert_eq!(bounded.count, 1);
        assert!(!bounded.truncated);
    }

    #[test]
    fn prepend_keeps_the_companions_consistent() {
        let mut bounded =
            BoundedWarnings::new((0..WARNINGS_CAP).map(|_| warning("MD022")).collect());
        assert!(!bounded.truncated);
        bounded.prepend(warning("BODY"));
        assert_eq!(bounded.warnings[0].rule, "BODY", "the head wins the slot");
        assert_eq!(bounded.warnings.len(), WARNINGS_CAP);
        assert_eq!(bounded.count, WARNINGS_CAP + 1);
        assert!(bounded.truncated);
    }

    #[test]
    fn the_fix_token_derives_from_the_rule_class() {
        assert_eq!(WarningFix::for_rule("MD022"), WarningFix::Fmt);
        assert_eq!(WarningFix::for_rule("TABLE-SEPARATOR"), WarningFix::Fmt);
        assert_eq!(WarningFix::for_rule("SECTIONS"), WarningFix::DoctorFix);
        assert_eq!(WarningFix::for_rule("WIKILINK"), WarningFix::Edit);
        assert_eq!(WarningFix::for_rule("BLOCKED-CYCLE"), WarningFix::Edit);
        assert_eq!(WarningFix::for_rule("BODY"), WarningFix::Edit);
        assert_eq!(WarningFix::for_rule("SOMETHING-ELSE"), WarningFix::Manual);
    }

    #[test]
    fn the_body_replacement_warning_names_the_removed_sections() {
        let warning = body_replace_warning(
            "issues/NASK-aaaaaa.md",
            "nimble\n\n## Context\n\nctx\n\n## Subtasks\n\n- [ ] one\n",
            "nimble\n\n## Context\n\nctx\n",
        )
        .expect("a changed body warns");
        assert_eq!(warning.rule, "BODY");
        assert_eq!(warning.fix, WarningFix::Edit);
        assert!(
            warning.message.contains("Subtasks"),
            "names what was replaced: {}",
            warning.message
        );
        assert!(
            !warning.message.contains("Context"),
            "only the removed section is named: {}",
            warning.message
        );
    }

    #[test]
    fn an_identical_body_write_carries_no_warning() {
        let body = "## Context\n\nctx\n";
        assert!(body_replace_warning("issues/NASK-aaaaaa.md", body, body).is_none());
    }

    #[test]
    fn a_container_only_replacement_states_the_container() {
        let warning = body_replace_warning("issues/NASK-aaaaaa.md", "old prose\n", "new prose\n")
            .expect("a changed body warns");
        assert!(
            warning.message.contains("replaced the description"),
            "states the replacement: {}",
            warning.message
        );
    }

    #[test]
    fn the_cheap_set_reports_schema_and_conformance_findings() {
        let vault = crate::vault::Vault::init(
            &crate::test_support::scratch_path(format!(
                "nask-warning-cheap-{}",
                std::process::id()
            )),
            "NASK",
        )
        .expect("vault init");
        let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Cheap\ncreated: now\nupdated: now\n---\n\n# Cheap\n\n## Context\n\nctx\n";
        let warnings = cheap_warnings(&vault, &vault.docs_dir().join("cheap.md"), text);
        assert!(
            warnings.iter().any(|warning| warning.rule == "SECTIONS"
                && warning.message.contains("required section")),
            "the missing required section is reported: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .all(|warning| warning.path == "docs/cheap.md"),
            "paths are vault-relative: {warnings:?}"
        );
        std::fs::remove_dir_all(&vault.root).ok();
    }
}
