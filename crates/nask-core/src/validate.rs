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
    violations.extend(duplicate_doc_id_violations(vault, &schema, &targets));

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
///
/// An id-address violation outranks the schema check: a declared-type
/// document whose `id` is not the vault shape keeps its kind and its path
/// and stem addresses but loses the id address, and saying so is the point
/// of the run — a schema error on the same file would bury it.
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
    let is_issue = crate::target::normalize_verbatim(path)
        .starts_with(crate::target::normalize_verbatim(&vault.issues_dir()));
    if !is_issue
        && !is_doc_template(vault, path)
        && let Some(id) = frontmatter
            .and_then(|fm| fm.get(serde_yaml::Value::String("id".to_string())))
            .and_then(serde_yaml::Value::as_str)
        && let Some(declared) = declared
        && schema.doc_types.contains_key(declared)
        && !crate::doc::is_valid_id(vault, id)
    {
        return Some(format!(
            "{}: id {id:?} is not a vault id: expected {}",
            path.display(),
            crate::doc::id_shape(vault)
        ));
    }
    let doc_type = if is_issue {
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

/// Whether `path` sits under the docs tree's `templates/` directory. A
/// template is scaffolding, not a document with an id address — the
/// resolver's doc walk and doctor's docs scan both leave it out — so the
/// id checks skip it too.
fn is_doc_template(vault: &Vault, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(vault.docs_dir()) else {
        return false;
    };
    relative.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| name == "templates")
    })
}

/// One id-address violation per checked document whose contract-shaped id
/// another document under `docs/` also claims: the address resolves to two
/// files (or the resolution refuses it as ambiguous), and nothing marks
/// which document should lose its id.
///
/// The id map is built from the whole docs tree, so a scoped run still
/// reports the collision it is part of; only the checked documents are
/// reported. A non-contract id is skipped — it is not an address, and
/// [`schema_violation`] owns that class.
fn duplicate_doc_id_violations(
    vault: &Vault,
    schema: &DocSchema,
    targets: &[PathBuf],
) -> Vec<String> {
    let docs_root = crate::target::normalize_verbatim(&vault.docs_dir());
    let Ok(paths) = crate::index::markdown_files(&vault.docs_dir()) else {
        return Vec::new();
    };
    let mut by_id: std::collections::BTreeMap<String, Vec<PathBuf>> =
        std::collections::BTreeMap::new();
    let mut id_of: std::collections::HashMap<PathBuf, String> = std::collections::HashMap::new();
    for path in paths {
        if is_doc_template(vault, &path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(document) = Document::parse(&text) else {
            continue;
        };
        let Some(frontmatter) = document.frontmatter.as_ref() else {
            continue;
        };
        let declared = frontmatter
            .get(serde_yaml::Value::String("type".to_string()))
            .and_then(serde_yaml::Value::as_str);
        let Some(id) = frontmatter
            .get(serde_yaml::Value::String("id".to_string()))
            .and_then(serde_yaml::Value::as_str)
        else {
            continue;
        };
        if !declared.is_some_and(|declared| schema.doc_types.contains_key(declared))
            || !crate::doc::is_valid_id(vault, id)
        {
            continue;
        }
        by_id.entry(id.to_string()).or_default().push(path.clone());
        id_of.insert(crate::target::normalize_verbatim(&path), id.to_string());
    }

    let mut violations = Vec::new();
    for target in targets {
        let key = crate::target::normalize_verbatim(target);
        if !key.starts_with(&docs_root) || is_doc_template(vault, target) {
            continue;
        }
        let Some(id) = id_of.get(&key) else {
            continue;
        };
        let Some(claimants) = by_id.get(id) else {
            continue;
        };
        if claimants.len() < 2 {
            continue;
        }
        let others: Vec<String> = claimants
            .iter()
            .filter(|path| path.as_path() != key.as_path())
            .map(|path| path.display().to_string())
            .collect();
        violations.push(format!(
            "{}: id {id} is also claimed by {}",
            target.display(),
            others.join(", ")
        ));
    }
    violations
}
