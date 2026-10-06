// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Whole-vault / scoped validate + lint run: schema
//! validation plus the per-file lint reports, in ONE seam shared by the
//! CLI `validate` command and the MCP `validate` tool so the two faces
//! cannot drift. The frontends map the typed result into their transport
//! envelopes (`nask_api::ValidateResult`).
//!
//! Target resolution is [`crate::lint::resolve_targets`] — the same seam
//! `nask lint [paths]` uses: an empty list checks every doc and issue, an
//! explicit list is resolved against the vault root (directories recurse,
//! containment and existence checked loudly).

use std::path::{Path, PathBuf};

use crate::lint::{self, FileReport, LintError};
use crate::parse::Document;
use crate::schema::{self, DocSchema};
use crate::vault::Vault;

/// Options of a validate + lint run.
pub struct ValidateOptions<'a> {
    /// Targets to check (vault-relative or absolute paths under the
    /// vault; directories recurse through their markdown files). Empty
    /// checks every doc and issue.
    pub paths: &'a [PathBuf],
    /// Drop clean-file reports from [`ValidateRun::findings`]: a file
    /// with no findings and no failing blocks is omitted (the
    /// `validated` count is unchanged).
    pub findings_only: bool,
}

/// Outcome of a validate + lint run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateRun {
    /// Number of documents checked.
    pub validated: usize,
    /// Per-file schema violations (empty when every checked file is
    /// schema-valid).
    pub violations: Vec<String>,
    /// Per-file lint reports (findings + block validation); clean files
    /// are included unless `findings_only` asked to prune them.
    pub findings: Vec<FileReport>,
}

/// Validate and lint the vault (or the given targets): schema violations
/// per file plus the full per-file lint reports, with the same target
/// resolution `nask lint [paths]` uses.
///
/// Per-file failures never abort the run: an unreadable file lands in
/// `violations` (the same behavior every validate face had before the
/// seam was unified).
///
/// # Errors
///
/// [`LintError`] when the schema cannot load, a target is outside the
/// vault or missing, or the vault-wide lint context cannot be collected.
pub fn validate_run(
    vault: &Vault,
    options: &ValidateOptions<'_>,
) -> Result<ValidateRun, LintError> {
    let schema = crate::doc::load_schema(vault)?;
    let targets = lint::resolve_targets(vault, options.paths)?;

    let mut violations = Vec::new();
    for path in &targets {
        if let Some(violation) = schema_violation(vault, &schema, path) {
            violations.push(violation);
        }
    }

    let rules = lint::vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) = lint::lint_context(vault)?;
    let input = lint::LintInput {
        vault,
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config()?,
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: vault.lint_blocks_mode()?,
    };
    let mut findings = Vec::new();
    for path in &targets {
        match lint::lint_file(&input, path) {
            Ok(report) => findings.push(report),
            // A failed file read surfaces as a violation at the report
            // boundary rather than aborting the whole run (the contract
            // both validate faces shipped).
            Err(error) => violations.push(error.to_string()),
        }
    }
    if options.findings_only {
        findings.retain(|report| !report.is_clean());
    }

    Ok(ValidateRun {
        validated: targets.len(),
        violations,
        findings,
    })
}

/// Schema-validate one file: `None` when valid, else the display line
/// both faces report. Issue files always validate as doc type `issue`
/// (their frontmatter `type` is the issue type, not a doc type).
fn schema_violation(vault: &Vault, schema: &DocSchema, path: &Path) -> Option<String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => return Some(format!("{}: io error: {error}", path.display())),
    };
    let document = match Document::parse(&text) {
        Ok(document) => document,
        Err(error) => return Some(format!("{}: parse error: {error}", path.display())),
    };
    let frontmatter = document.frontmatter.as_ref();
    let declared = frontmatter
        .and_then(|fm| fm.get(serde_yaml::Value::String("type".to_string())))
        .and_then(serde_yaml::Value::as_str);
    let doc_type = if crate::target::normalize_verbatim(path)
        .starts_with(crate::target::normalize_verbatim(&vault.issues_dir()))
    {
        "issue"
    } else {
        declared.unwrap_or("doc")
    };
    let empty = serde_yaml::Mapping::new();
    let frontmatter = frontmatter.unwrap_or(&empty);
    schema::validate_doc(schema, doc_type, frontmatter)
        .err()
        .map(|error| format!("{}: {error}", path.display()))
}
