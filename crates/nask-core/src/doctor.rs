// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doctor: the vault health-check and repair catalogue.
//!
//! ONE shared run for both frontends:
//! the CLI renders [`DoctorRun::events`] as human lines (`vault doctor`,
//! `vault doctor fix`) and the MCP `doctor_fix` tool returns the same
//! report as structured content, so the check/repair catalogue cannot
//! drift between transports.
//!
//! Repair areas are `workflow`, `gating`, `layout`, `slugs`,
//! `sections`, `templates`, `archive`, `managed`, `index`. A run either
//! covers every area (the default) or exactly the selected ones (`--only`),
//! and paths scope the run to the document-level `sections` area (combining
//! paths with a vault-level area is a loud error). `managed` sits before
//! `index`: its register repairs can move the derived index's fingerprint,
//! and `index` stays the run's last repair so it observes every earlier
//! area's landed change.
//!
//! Exit contract (R5): a fix run is healthy again only when no findings
//! remain; a dry run reports the projection (findings that would
//! remain).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_yaml::{Mapping, Value};

use crate::config::{ManagedPathFinding, ManagedPathRepair};
use crate::conformance::{self, RuleSeverity};
use crate::doc;
use crate::hierarchy;
use crate::index;
use crate::issue::{self, IssueStatus};
use crate::lint;
use crate::parse::{self, Document};
use crate::reindex;
use crate::schema::{self, DocSchema};
use crate::subtask;
use crate::template;
use crate::tool_filter::ToolAnnotation;
use crate::vault::Vault;

/// One repairable area of the doctor catalogue: the `--only`
/// enum, 1:1 with the repair catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DoctorArea {
    /// Pin the effective workflow config explicitly.
    Workflow,
    /// Normalize retired `tools:` names and rewrite `nask.yaml`.
    Gating,
    /// Move loose/mismatched issues into their status directory and
    /// scaffold the machine's missing status directories.
    Layout,
    /// Migrate legacy `<ID>.md` stems to `<ID>-<slug>.md`, and report a
    /// live issue whose stem does not address the id it carries.
    Slugs,
    /// Backfill missing required sections and (`--skeleton-only`) strip
    /// template-verbatim prose.
    Sections,
    /// Move legacy flat templates into the split layout.
    Templates,
    /// Compact dirty or structurally broken closed archives.
    Archive,
    /// Repair the in-place register: remove stale or gitignored entries and
    /// rekey same-file case mismatches, touching `.nask/nask.yaml` only.
    Managed,
    /// Rebuild the derived full-text index.
    Index,
}

impl DoctorArea {
    /// Every area, in catalogue order.
    pub const ALL: [Self; 9] = [
        Self::Workflow,
        Self::Gating,
        Self::Layout,
        Self::Slugs,
        Self::Sections,
        Self::Templates,
        Self::Archive,
        Self::Managed,
        Self::Index,
    ];

    /// The wire/`--only` name of the area.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Workflow => "workflow",
            Self::Gating => "gating",
            Self::Layout => "layout",
            Self::Slugs => "slugs",
            Self::Sections => "sections",
            Self::Templates => "templates",
            Self::Archive => "archive",
            Self::Managed => "managed",
            Self::Index => "index",
        }
    }

    /// Parse a `--only` value; `None` when the name is unknown.
    #[must_use]
    pub fn from_wire(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|area| area.wire_name() == name)
    }

    /// Whether the area is vault-level — every area except the
    /// document-scoped `sections` (paths select document scope).
    #[must_use]
    pub const fn is_vault_level(self) -> bool {
        !matches!(self, Self::Sections)
    }
}

/// Options of a doctor run.
pub struct DoctorOptions<'a> {
    /// Document-scope targets (vault-relative or absolute paths under the
    /// vault; directories recurse). Non-empty selects the document scope:
    /// only the `sections` area runs, and combining paths with a
    /// vault-level `--only` area is a loud error.
    pub paths: &'a [PathBuf],
    /// Restrict the run to these areas; empty selects every area. A
    /// non-empty selection (or paths) focuses the run: cross-cutting
    /// checks that belong to no area are skipped (an area scopes checks
    /// and repairs together).
    pub only: &'a [DoctorArea],
    /// Apply the repairs (`vault doctor fix`); `false` diagnoses only.
    pub fix: bool,
    /// Plan the repairs without writing (`doctor fix --dry-run`); the
    /// report's `healthy` is the projection after the planned repairs.
    pub dry_run: bool,
    /// `doctor fix --skeleton-only`: strip template-verbatim prose from
    /// existing sections in addition to the backfill (destructive,
    /// explicit consent).
    pub skeleton_only: bool,
    /// The gating surface table the `tools:` check reasons about — the
    /// frontends supply their own registry table (core never depends on
    /// the DTO layer).
    pub annotations: &'a [ToolAnnotation],
}

/// The kind of one report event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorEventKind {
    /// A check outcome: `healthy` says whether it found nothing;
    /// `fixable` says whether every finding it reported is repairable by
    /// a fix run over the selected areas.
    Check {
        /// Whether the check found nothing.
        healthy: bool,
        /// Whether every finding is repairable.
        fixable: bool,
    },
    /// A repair that ran (or, under `--dry-run`, would run).
    Repair,
}

/// One line-group of the doctor report, in execution order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorEvent {
    /// Stable check/repair identifier for the structured face.
    pub id: String,
    /// The area the event belongs to (`None` for cross-cutting checks and
    /// hygiene repairs).
    pub area: Option<DoctorArea>,
    /// The event kind.
    pub kind: DoctorEventKind,
    /// The human rows: the ok line for a healthy check, every finding row
    /// for an unhealthy check, the action lines for a repair.
    pub lines: Vec<String>,
}

/// One doctor run's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorRun {
    /// The events, in execution order.
    pub events: Vec<DoctorEvent>,
    /// Whether no findings remain: the residual state after a fix run, the
    /// current state for a diagnose run, or the projected state for a dry
    /// run (findings that the planned repairs would remove do not count).
    pub healthy: bool,
}

/// Doctor failures.
#[derive(Debug, thiserror::Error)]
pub enum DoctorError {
    /// Paths were combined with a vault-level `--only` area.
    #[error(
        "cannot combine paths with the vault-level --only area {area}: paths select the \
         document scope (--only sections)"
    )]
    PathsWithVaultArea {
        /// The offending area's wire name.
        area: &'static str,
    },
    /// A document operation failed.
    #[error(transparent)]
    Doc(#[from] doc::DocError),
    /// An I/O error occurred.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The document text failed to parse.
    #[error(transparent)]
    Parse(#[from] parse::ParseError),
    /// An issue-tree operation failed.
    #[error(transparent)]
    Issue(#[from] issue::IssueError),
    /// A vault/config operation failed.
    #[error(transparent)]
    Vault(#[from] crate::vault::VaultError),
    /// A template operation failed.
    #[error(transparent)]
    Template(#[from] template::TemplateError),
    /// The derived index failed to build or open.
    #[error(transparent)]
    Index(#[from] index::IndexError),
    /// The archive could not be read or compacted.
    #[error(transparent)]
    Archive(#[from] crate::archive::ArchiveError),
    /// The lint context could not be collected.
    #[error(transparent)]
    Lint(#[from] lint::LintError),
    /// Id generation failed during a repair.
    #[error(transparent)]
    Ids(#[from] crate::ids::IdsError),
    /// A document carries no frontmatter `type` to resolve its manifest.
    #[error("missing type in the document frontmatter")]
    MissingType,
    /// A repair addresses a path the vault's `managed_paths:` register
    /// declares. The register is repository-authored and the repair is
    /// confined to the register itself, so the file is never written.
    #[error(
        "doctor does not repair a registered file: {0} is declared in managed_paths in \
         nask.yaml"
    )]
    Registered(PathBuf),
    /// The YAML config is not a mapping.
    #[error("nask.yaml must be a YAML mapping")]
    NaskYamlNotMapping,
    /// A serialization step failed.
    #[error("{0}")]
    Message(String),
}

/// Run the doctor catalogue over `vault`.
///
/// # Errors
///
/// [`DoctorError::PathsWithVaultArea`] for a forbidden `paths` + `--only`
/// combination, and the underlying core errors of the checks/repairs.
pub fn doctor_run(vault: &Vault, options: &DoctorOptions<'_>) -> Result<DoctorRun, DoctorError> {
    doctor_run_with_hooks(vault, options, &issue::RepairHooks::default())
}

/// [`doctor_run`] with the repair test hooks (see [`issue::RepairHooks`]):
/// the only way to drive the repair fixpoint's deferral and bound states,
/// which the repairs cannot produce by themselves.
#[doc(hidden)]
pub fn doctor_run_with_repair_hooks_for_test(
    vault: &Vault,
    options: &DoctorOptions<'_>,
    hooks: &issue::RepairHooks<'_>,
) -> Result<DoctorRun, DoctorError> {
    doctor_run_with_hooks(vault, options, hooks)
}

#[expect(
    clippy::too_many_lines,
    reason = "the doctor check catalogue is one flat sequence of independent checks"
)]
fn doctor_run_with_hooks(
    vault: &Vault,
    options: &DoctorOptions<'_>,
    hooks: &issue::RepairHooks<'_>,
) -> Result<DoctorRun, DoctorError> {
    let document_scope = !options.paths.is_empty();
    if document_scope && let Some(area) = options.only.iter().find(|area| area.is_vault_level()) {
        return Err(DoctorError::PathsWithVaultArea {
            area: area.wire_name(),
        });
    }
    // No `--only` and no paths = the full catalogue; `--only`
    // = exactly those areas (checks and repairs scoped together); paths =
    // the document-scoped `sections` area.
    let areas: Vec<DoctorArea> = if document_scope {
        vec![DoctorArea::Sections]
    } else if options.only.is_empty() {
        DoctorArea::ALL.to_vec()
    } else {
        options.only.to_vec()
    };
    let full = options.only.is_empty() && !document_scope;
    let selected = |area: DoctorArea| areas.contains(&area);

    let mut b = ReportBuilder::new(options, full);
    b.push_info("vault", format!("vault: ok ({})", vault.root.display()));

    // ── Cross-cutting config checks (the full catalogue only) ──────────
    if full {
        match vault.lint_blocks_mode() {
            Ok(mode) => b.push_check(
                "lint-blocks",
                None,
                true,
                format!(
                    "lint blocks: {}",
                    match mode {
                        crate::lint_block::BlockParserMode::Strict => "strict",
                        crate::lint_block::BlockParserMode::Heuristic => "heuristic",
                    }
                ),
                Vec::new(),
                false,
            ),
            Err(error) => b.push_check(
                "lint-blocks",
                None,
                false,
                String::new(),
                vec![format!("lint blocks: broken ({error})")],
                false,
            ),
        }
        match vault.index_auto() {
            Ok(auto) => b.push_check(
                "index-config",
                None,
                true,
                if auto {
                    "index config: auto (auto-indexing on)".to_string()
                } else {
                    "index config: manual (auto-indexing off — queries use the last built index; \
                     nask vault index rebuild rebuilds, or nask vault doctor fix)"
                        .to_string()
                },
                Vec::new(),
                false,
            ),
            Err(error) => b.push_check(
                "index-config",
                None,
                false,
                String::new(),
                vec![format!("index config: broken ({error})")],
                false,
            ),
        }
        let shape_findings = crate::config::block_shape_findings(
            &std::fs::read_to_string(crate::config::config_path(vault)).unwrap_or_default(),
        );
        b.push_check(
            "block-shapes",
            None,
            shape_findings.is_empty(),
            if shape_findings.is_empty() {
                "block shapes: ok".to_string()
            } else {
                String::new()
            },
            shape_findings,
            false,
        );
        let key_findings = crate::config::block_key_findings(
            &std::fs::read_to_string(crate::config::config_path(vault)).unwrap_or_default(),
        );
        b.push_check(
            "block-keys",
            None,
            key_findings.is_empty(),
            if key_findings.is_empty() {
                "block keys: ok".to_string()
            } else {
                String::new()
            },
            key_findings,
            false,
        );
    }

    if selected(DoctorArea::Workflow) {
        workflow_check(vault, &mut b);
    }
    if selected(DoctorArea::Gating) {
        gating_check(vault, &mut b);
    }
    if full {
        paths_checks(vault, &mut b);
    }

    // ── Schema + document walk ─────────────────────────────────────────
    let schema = match doc::load_schema(vault) {
        Ok(schema) => {
            if full {
                b.push_info(
                    "schema",
                    format!("schema: ok ({} doc types)", schema.doc_types.len()),
                );
            }
            Some(schema)
        }
        Err(error) => {
            b.push_check(
                "schema",
                None,
                false,
                String::new(),
                vec![format!("schema: broken ({error})")],
                false,
            );
            None
        }
    };

    let mut all_docs = doctor_doc_paths(vault)?;
    // A register entry is named, not walked: the repairs are confined to
    // the content roots, and the register's own area reports the entry
    // without ever writing the file.
    all_docs.retain(|path| !registered_file(vault, path));
    let mut issue_paths = index::markdown_files(vault, &vault.issues_dir())?;
    issue_paths.retain(|path| !registered_file(vault, path));
    if full {
        b.push_info(
            "documents",
            format!(
                "documents: {} ({} issues)",
                all_docs.len() + issue_paths.len(),
                issue_paths.len()
            ),
        );
    }

    let mut parse_errors: Vec<String> = Vec::new();
    let mut value_errors: Vec<String> = Vec::new();
    // The same parse that validates a document carries its frontmatter id
    // and declared type, so the id checks below cost no extra read.
    let mut doc_ids: Vec<DocIdEntry> = Vec::new();
    for path in &all_docs {
        match check_parse(path) {
            Ok(document) => {
                if let Some(id) = crate::ids::frontmatter_id_of(&document) {
                    doc_ids.push(DocIdEntry {
                        path: path.clone(),
                        id,
                        declared_type: document
                            .frontmatter
                            .as_ref()
                            .and_then(|frontmatter| {
                                frontmatter.get(Value::String("type".to_string()))
                            })
                            .and_then(Value::as_str)
                            .filter(|value| !value.trim().is_empty())
                            .map(str::to_string),
                        id_repaired: false,
                    });
                }
            }
            Err(report) => parse_errors.push(report),
        }
    }
    for path in &issue_paths {
        if let Err(report) = check_parse(path) {
            parse_errors.push(report);
        }
    }
    for path in &issue_paths {
        if let Err(report) = check_issue_values(path) {
            value_errors.push(report);
        }
    }
    // Issue files must also parse as *issues*: `type` is mandatory and
    // the issue parse contract is strict, so an issue that fails
    // issue-parse is a loud parse finding naming the file — never a
    // silent skip. The parsed issues feed the subtask and type/hierarchy
    // sections below; archived closed records join them too (they have no
    // markdown file to repair, so the synthetic path carries the id and
    // the fix passes skip them).
    let mut parsed_issues = Vec::new();
    for path in &issue_paths {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        match issue::parse_issue(&crate::graph::vault_relative_path(vault, path), &text) {
            Ok(parsed) => parsed_issues.push((path.clone(), parsed)),
            Err(error) => parse_errors.push(format!(
                "{}: {error}",
                crate::graph::vault_relative_path(vault, path)
            )),
        }
    }
    let archive_records = if full {
        let archive_path = crate::archive::closed_archive_path(vault);
        crate::archive::closed_effective_records(vault)?
            .into_iter()
            .map(|archived| {
                (
                    PathBuf::from(format!("{}#{}", archive_path.display(), archived.id)),
                    archived,
                )
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    // The live walk's issue count: the archive records below carry
    // synthetic `<archive>#<id>` paths, and a hydrated issue legitimately
    // appears in both — the duplicate check must see the live files alone.
    let live_issue_count = parsed_issues.len();
    parsed_issues.extend(archive_records);
    if !parse_errors.is_empty() || full {
        let healthy = parse_errors.is_empty();
        b.push_check(
            "parse",
            None,
            healthy,
            "parse errors: none".to_string(),
            parse_errors,
            false,
        );
    }
    if !value_errors.is_empty() || full {
        let healthy = value_errors.is_empty();
        b.push_check(
            "values",
            None,
            healthy,
            "value errors: none".to_string(),
            value_errors,
            false,
        );
    }

    // ── Id collisions (cross-cutting) ──────────────────────────────────
    // Run after the issue records (including archived ones) are complete:
    // a doc must not share ANY issue identity, archived included. The
    // duplicate check is the live walk alone — an archived record whose id
    // still has a markdown file is the hydrated state, not a duplicate.
    if full {
        id_collisions_check(vault, &mut b, &mut doc_ids, &parsed_issues);
        issue_id_duplicates_check(&mut b, &parsed_issues[..live_issue_count]);
        // The collision repair below runs first and owns an entry's id for
        // the rest of the run: it marks the entry and, on a real repair,
        // replaces the id. The format check therefore cannot re-mint a
        // document the collision check just fixed, and the duplicate
        // report cannot see an id this run removed — otherwise a healthy
        // fix run would report a stale duplicate and exit non-zero.
        doc_id_format_check(vault, &mut b, schema.as_ref(), &mut doc_ids);
        doc_id_duplicates_check(vault, &mut b, schema.as_ref(), &doc_ids);
    }

    // ── Schema docs (cross-cutting) ─────────────────────────────────────
    let mut foreign_doc_paths = HashSet::new();
    if let Some(schema) = &schema {
        let mut schema_errors: Vec<String> = Vec::new();
        for path in &all_docs {
            if !path.starts_with(vault.docs_dir()) {
                continue;
            }
            if let Ok(Some(reason)) = doc::nask_doc_problem(schema, path) {
                foreign_doc_paths.insert(path.clone());
                // The hint must match what `nask doc import` can do: a
                // nask-shaped doc that only fails schema validation
                // (schema drift) no-ops on import forever — only a
                // frontmatter repair fixes it; genuinely foreign docs
                // keep the conversion hint.
                let hint = if doc::import_can_convert(&reason) {
                    "run nask doc import to convert"
                } else {
                    "repair the frontmatter to satisfy the schema"
                };
                schema_errors.push(format!(
                    "[SCHEMA] {}: not-a-nask-doc ({reason}; {hint})",
                    path.display()
                ));
            }
        }
        if !schema_errors.is_empty() || full {
            let healthy = schema_errors.is_empty();
            b.push_check(
                "schema-docs",
                None,
                healthy,
                "schema docs: ok".to_string(),
                schema_errors,
                false,
            );
        }
    }

    // ── Layout + slugs ──────────────────────────────────────────────────
    // The two areas share ONE simulated tree: the layout projection lands its
    // moves on it before the slugs candidates are enumerated and projected,
    // which is the order and the fixpoint the fix itself runs. A dry run that
    // projected each area against the pre-fix tree would promise a rename out
    // of a directory layout is about to vacate, and would miss the refusals
    // the composed run reports.
    let mut projected = issue::TreeOverlay::default();
    if selected(DoctorArea::Layout) {
        layout_check(vault, &mut b, &mut all_docs, hooks, &mut projected)?;
    }
    if selected(DoctorArea::Slugs) {
        slugs_check(vault, &mut b, hooks, &mut projected)?;
        // The live slice alone: an archive record has no markdown stem to
        // address, and a hydrated issue keeps a live file whose stem is the
        // one under test.
        issue_id_address_check(&mut b, &parsed_issues[..live_issue_count]);
    }

    // ── Portability (cross-cutting) ─────────────────────────────────────
    if full {
        let portability = crate::vault::portability_findings(vault)?;
        let rows: Vec<String> = portability
            .iter()
            .map(|finding| {
                format!(
                    "[{}] {}: {}",
                    finding.tag,
                    finding.path.display(),
                    finding.detail
                )
            })
            .collect();
        let healthy = rows.is_empty();
        b.push_check(
            "portability",
            None,
            healthy,
            "portability: ok".to_string(),
            rows,
            false,
        );
    }

    // ── Sections (conformance) ──────────────────────────────────────────
    // The link and ADR-identity context is collected once for both the
    // document-level conformance pass and the cross-cutting link checks:
    // the ADR claim ledger rides it, so one run never walks the docs tree
    // for claims twice.
    let links = if selected(DoctorArea::Sections) || full {
        Some(lint::link_lint_context(vault, &lint::live_issues(vault)?)?)
    } else {
        None
    };
    if selected(DoctorArea::Sections)
        && let Some(links) = links.as_ref()
    {
        sections_check(
            vault,
            &mut b,
            schema.as_ref(),
            &all_docs,
            &foreign_doc_paths,
            &projected,
            links,
        )?;
    }

    // ── Templates ───────────────────────────────────────────────────────
    if selected(DoctorArea::Templates) {
        templates_check(vault, &mut b, schema.as_ref());
    }

    // ── Supersedes + dependency cycles (cross-cutting) ──────────────────
    if full && let Some(links) = links.as_ref() {
        link_checks(vault, &mut b, &all_docs, &projected, links)?;
    }

    // ── Archive ─────────────────────────────────────────────────────────
    if selected(DoctorArea::Archive) {
        archive_check(vault, &mut b)?;
    }

    // ── Cross-cutting consistency checks ────────────────────────────────
    if full {
        subtask_check(&mut b, &parsed_issues);
        type_hierarchy_check(vault, &mut b, &parsed_issues);
        updated_history_check(vault, &mut b, &all_docs, &projected)?;
        hygiene_check(vault, &mut b)?;
    }

    // ── Managed register ────────────────────────────────────────────────
    if selected(DoctorArea::Managed) {
        managed_check(vault, &mut b);
    }

    // ── Index ───────────────────────────────────────────────────────────
    if selected(DoctorArea::Index) {
        index_check(vault, &mut b)?;
    }

    Ok(b.finish())
}

/// The register-versus-tree check and register repairs (area `managed`).
///
/// The area reports every [`ManagedPathFinding`] and repairs only by editing
/// `.nask/nask.yaml`: a stale or gitignored entry is removed, a same-file
/// case mismatch is rekeyed to the on-disk spelling, and report-only
/// findings stay residual. The register is re-read when the area runs, so an
/// earlier area's `nask.yaml` write is observed.
fn managed_check(vault: &Vault, b: &mut ReportBuilder<'_>) {
    let findings = crate::config::managed_path_findings(vault);
    managed_check_with(vault, b, &findings);
}

/// [`managed_check`] over an explicit finding set: the seam the same-file
/// case repair is tested through, because a case-sensitive filesystem cannot
/// produce that state naturally.
#[expect(
    clippy::too_many_lines,
    reason = "the managed repair planner and its residual reporting are one flat pass over the findings"
)]
fn managed_check_with(vault: &Vault, b: &mut ReportBuilder<'_>, findings: &[ManagedPathFinding]) {
    let row = |finding: &ManagedPathFinding| format!("[{}] {finding}", finding.rule);
    if !b.fix() {
        let rows: Vec<String> = findings.iter().map(&row).collect();
        let healthy = rows.is_empty();
        let fixable = findings
            .iter()
            .all(|finding| !matches!(finding.repair, ManagedPathRepair::None));
        b.push_check(
            "managed",
            Some(DoctorArea::Managed),
            healthy,
            "managed: ok".to_string(),
            rows,
            fixable,
        );
        return;
    }
    let mut residual = Vec::new();
    let mut residual_has_none = false;
    // The register key of an entry after its own earlier repair: a
    // same-file case rekey changes the key, so the entry's later findings
    // (a gitignored warning, say) target the new spelling.
    let mut rekeyed: Vec<(String, String)> = Vec::new();
    // Keys whose entry this run removed (or, under a dry run, planned to
    // remove): the entry is gone, so a later finding for the same key —
    // the unknown-type row after a gitignored removal — is not residual.
    let mut removed: Vec<String> = Vec::new();
    for finding in findings {
        let key = effective_managed_key(&finding.key, &rekeyed);
        if removed.contains(&key) {
            continue;
        }
        match &finding.repair {
            ManagedPathRepair::RemoveEntry => {
                let reason = managed_removal_reason(finding.rule);
                // A removal moves the index fingerprint only when the key
                // is resolvable before the removal; a stale key was never
                // in the snapshot.
                let index_source = crate::config::key_is_resolvable(vault, &key);
                if b.dry_run() {
                    let line = format!("managed: would remove {key} ({reason})");
                    if index_source {
                        b.push_repair(Some(DoctorArea::Managed), line);
                    } else {
                        b.push_unindexed_repair(Some(DoctorArea::Managed), line);
                    }
                    removed.push(key);
                } else {
                    match crate::config_edit::remove_managed_path(vault, &key, b.annotations()) {
                        Ok(result) if result.changed => {
                            let line = format!("managed: removed {key} ({reason})");
                            if index_source {
                                b.push_repair(Some(DoctorArea::Managed), line);
                            } else {
                                b.push_unindexed_repair(Some(DoctorArea::Managed), line);
                            }
                            removed.push(key);
                        }
                        Ok(_) => residual.push(format!(
                            "{} (removal made no change: {key} is not declared in the register)",
                            row(finding)
                        )),
                        Err(error) => {
                            residual.push(format!("{} (repair failed: {error})", row(finding)));
                        }
                    }
                }
            }
            ManagedPathRepair::Rekey { on_disk_key } => {
                if b.dry_run() {
                    b.push_repair(
                        Some(DoctorArea::Managed),
                        format!(
                            "managed: would rewrite key {} -> {on_disk_key} (declared type {})",
                            finding.key, finding.declared_type
                        ),
                    );
                    rekeyed.push((finding.key.clone(), on_disk_key.clone()));
                } else {
                    match crate::config_edit::rekey_managed_path(
                        vault,
                        &finding.key,
                        on_disk_key,
                        &finding.declared_type,
                        b.annotations(),
                    ) {
                        Ok(result) if result.changed => {
                            b.push_repair(
                                Some(DoctorArea::Managed),
                                format!(
                                    "managed: rewrote key {} -> {on_disk_key} (declared type {})",
                                    finding.key, finding.declared_type
                                ),
                            );
                            rekeyed.push((finding.key.clone(), on_disk_key.clone()));
                        }
                        Ok(_) => residual.push(format!(
                            "{} (rekey made no change: the register already reads that way)",
                            row(finding)
                        )),
                        Err(error) => {
                            residual.push(format!("{} (repair failed: {error})", row(finding)));
                        }
                    }
                }
            }
            ManagedPathRepair::None => {
                residual_has_none = true;
                residual.push(row(finding));
            }
        }
    }
    let healthy = residual.is_empty();
    let fixable = !residual_has_none;
    b.push_check(
        "managed",
        Some(DoctorArea::Managed),
        healthy,
        "managed: ok".to_string(),
        residual,
        fixable,
    );
}

/// The register key an entry is addressed by after its own earlier repair.
fn effective_managed_key(key: &str, rekeyed: &[(String, String)]) -> String {
    rekeyed
        .iter()
        .rev()
        .find(|(old, _)| old == key)
        .map_or_else(|| key.to_string(), |(_, new)| new.clone())
}

/// The human reason a managed removal row carries.
fn managed_removal_reason(rule: &str) -> &'static str {
    match rule {
        crate::config::MANAGED_STALE => "stale entry",
        crate::config::MANAGED_GITIGNORED => "gitignored path",
        _ => "register finding",
    }
}

/// The accumulator that turns check/repair outcomes into ordered events.
struct ReportBuilder<'a> {
    options: &'a DoctorOptions<'a>,
    full: bool,
    events: Vec<DoctorEvent>,
    healthy: bool,
    /// Whether a recorded repair writes a file or register entry the
    /// derived index fingerprints. The index check is the last area, so at
    /// that point this is the run's own answer to "will the repairs move
    /// the index's staleness inputs?" — the plan, not one area's projection.
    index_source_writes: bool,
}

impl<'a> ReportBuilder<'a> {
    const fn new(options: &'a DoctorOptions<'a>, full: bool) -> Self {
        Self {
            options,
            full,
            events: Vec::new(),
            healthy: true,
            index_source_writes: false,
        }
    }

    const fn dry_run(&self) -> bool {
        self.options.dry_run
    }

    const fn skeleton_only(&self) -> bool {
        self.options.skeleton_only
    }

    const fn fix(&self) -> bool {
        self.options.fix
    }

    const fn annotations(&self) -> &[ToolAnnotation] {
        self.options.annotations
    }

    /// Record one check.
    fn push_check(
        &mut self,
        id: &str,
        area: Option<DoctorArea>,
        healthy: bool,
        ok_line: String,
        finding_lines: Vec<String>,
        fixable: bool,
    ) {
        if !healthy {
            self.healthy = false;
        }
        let lines = if healthy {
            vec![ok_line]
        } else {
            finding_lines
        };
        self.events.push(DoctorEvent {
            id: id.to_string(),
            area,
            kind: DoctorEventKind::Check { healthy, fixable },
            lines,
        });
    }

    /// Record an informational line that is always healthy.
    fn push_info(&mut self, id: &str, line: String) {
        self.push_check(id, None, true, line, Vec::new(), false);
    }

    /// Record a repair action (or its dry-run plan) whose write lands on a
    /// source the derived index fingerprints: a file under a content root,
    /// a closed-archive log, or a register repair that moves the
    /// registered-file fingerprint (removing a resolvable entry or rekeying
    /// a key).
    fn push_repair(&mut self, area: Option<DoctorArea>, line: String) {
        self.index_source_writes = true;
        self.push_repair_event(area, line);
    }

    /// Record a repair action (or its dry-run plan) confined to writes the
    /// derived index does not fingerprint: `nask.yaml` edits that cannot
    /// move the registered-file fingerprint (a stale-entry removal), the
    /// template tree. Such a write cannot move the index's staleness
    /// inputs, so the dry run keeps the real freshness reading for it.
    fn push_unindexed_repair(&mut self, area: Option<DoctorArea>, line: String) {
        self.push_repair_event(area, line);
    }

    /// Append one repair event; the caller says whether its write is an
    /// index source.
    fn push_repair_event(&mut self, area: Option<DoctorArea>, line: String) {
        self.events.push(DoctorEvent {
            id: area.map_or_else(
                || "hygiene".to_string(),
                |area| area.wire_name().to_string(),
            ),
            area,
            kind: DoctorEventKind::Repair,
            lines: vec![line],
        });
    }

    /// Whether a recorded repair writes a source the derived index
    /// fingerprints: under a dry run a write the fix will perform, under a
    /// fix run one it has performed.
    const fn writes_index_sources(&self) -> bool {
        self.index_source_writes
    }

    /// The report's final health. A dry run projects: findings that the
    /// planned repairs would remove do not count.
    fn finish(mut self) -> DoctorRun {
        if self.options.dry_run {
            self.healthy = self.events.iter().all(|event| match event.kind {
                DoctorEventKind::Check { healthy, fixable } => healthy || fixable,
                DoctorEventKind::Repair => true,
            });
        }
        DoctorRun {
            events: self.events,
            healthy: self.healthy,
        }
    }
}

/// The workflow check + pin repair (area `workflow`).
fn workflow_check(vault: &Vault, b: &mut ReportBuilder<'_>) {
    let nask_yaml = vault.root.join(".nask").join("nask.yaml");
    let yaml_text = fs::read_to_string(&nask_yaml).unwrap_or_default();
    if crate::workflow::has_explicit_status_config(&yaml_text) {
        match vault.status_machine() {
            Ok(machine) => b.push_check(
                "workflow",
                Some(DoctorArea::Workflow),
                true,
                format!(
                    "workflow: configured ({})",
                    if machine.fsm {
                        "status_fsm: true"
                    } else {
                        "status_fsm: false (free-form)"
                    }
                ),
                Vec::new(),
                false,
            ),
            Err(error) => b.push_check(
                "workflow",
                Some(DoctorArea::Workflow),
                false,
                String::new(),
                vec![format!("workflow: broken ({error})")],
                false,
            ),
        }
        return;
    }
    if !b.fix() {
        // The unpinned default is informational (not a finding): the
        // vault behaves deterministically on the compiled-in simple
        // machine, and a fix run pins it explicitly.
        b.push_check(
            "workflow",
            Some(DoctorArea::Workflow),
            true,
            "workflow: default (simple — no status config; nask vault doctor fix pins it \
             explicitly)"
                .to_string(),
            Vec::new(),
            true,
        );
        return;
    }
    if b.dry_run() {
        b.push_unindexed_repair(
            Some(DoctorArea::Workflow),
            "workflow: would pin explicit status config (status_fsm: true + the simple \
             sequence/exit rules)"
                .to_string(),
        );
        b.push_check(
            "workflow",
            Some(DoctorArea::Workflow),
            false,
            String::new(),
            vec!["workflow: default (simple — no status config; would be pinned)".to_string()],
            true,
        );
        return;
    }
    match vault.pin_workflow_config() {
        Ok(true) => {
            b.push_unindexed_repair(
                Some(DoctorArea::Workflow),
                "workflow: pinned explicit status config (status_fsm: true + the simple \
                 sequence/exit rules)"
                    .to_string(),
            );
            b.push_check(
                "workflow",
                Some(DoctorArea::Workflow),
                true,
                "workflow: configured (already pinned)".to_string(),
                Vec::new(),
                false,
            );
        }
        Ok(false) => b.push_check(
            "workflow",
            Some(DoctorArea::Workflow),
            true,
            "workflow: configured (already pinned)".to_string(),
            Vec::new(),
            false,
        ),
        Err(error) => b.push_check(
            "workflow",
            Some(DoctorArea::Workflow),
            false,
            String::new(),
            vec![format!("workflow: pin failed ({error})")],
            false,
        ),
    }
}

/// The tools-gating check + retired-name rewrite repair (area `gating`).
#[expect(
    clippy::too_many_lines,
    reason = "the gating check + retired-name rewrite is one flat sequence"
)]
fn gating_check(vault: &Vault, b: &mut ReportBuilder<'_>) {
    let config = match vault.tool_gating_config() {
        Err(error) => {
            b.push_check(
                "gating",
                Some(DoctorArea::Gating),
                false,
                String::new(),
                vec![format!("tools gating: broken ({error})")],
                false,
            );
            return;
        }
        Ok(config) => config,
    };
    match crate::tool_filter::ToolFilter::new(config.clone(), b.annotations()) {
        Ok(filter) => b.push_check(
            "gating",
            Some(DoctorArea::Gating),
            true,
            format!("tools gating: ok ({} known names)", filter.tool_count()),
            Vec::new(),
            false,
        ),
        Err(crate::tool_filter::ToolFilterError::UnknownTool(name)) => {
            let retired = crate::tool_filter::retired_tool_route(&name).is_some();
            let mut lines = vec![format!(
                "tools gating: stale name {name:?}{}",
                if retired {
                    " (retired by the element-op fold)"
                } else {
                    " (unknown)"
                }
            )];
            let mut repaired = false;
            if retired && b.fix() {
                if b.dry_run() {
                    let (_, notes) = crate::tool_filter::normalize_gating_config(config);
                    for note in &notes {
                        b.push_unindexed_repair(
                            Some(DoctorArea::Gating),
                            format!("tools gating: would normalize {note}"),
                        );
                    }
                    b.push_unindexed_repair(
                        Some(DoctorArea::Gating),
                        "tools gating: would rewrite nask.yaml (the rewrite does not preserve \
                         comments; unknown keys inside tools: are dropped)"
                            .to_string(),
                    );
                } else {
                    let (normalized, notes) = crate::tool_filter::normalize_gating_config(config);
                    for note in &notes {
                        b.push_unindexed_repair(
                            Some(DoctorArea::Gating),
                            format!("tools gating: normalized {note}"),
                        );
                    }
                    match rewrite_nask_yaml_tools(vault, &normalized) {
                        Ok(()) => {
                            b.push_unindexed_repair(
                                Some(DoctorArea::Gating),
                                "tools gating: nask.yaml rewritten (rewrite does not preserve \
                                 comments; unknown keys inside tools: are dropped)"
                                    .to_string(),
                            );
                            // R5: a successful rewrite leaves no findings.
                            b.push_check(
                                "gating",
                                Some(DoctorArea::Gating),
                                true,
                                "tools gating: ok (rewritten)".to_string(),
                                Vec::new(),
                                false,
                            );
                            return;
                        }
                        Err(error) => {
                            lines.push(format!("tools gating: config rewrite failed ({error})"));
                        }
                    }
                }
            }
            if retired && !repaired {
                lines.push(
                    "tools gating: run nask vault doctor fix to substitute the retired names \
                     with their successors"
                        .to_string(),
                );
            }
            repaired = false;
            let _ = repaired;
            b.push_check(
                "gating",
                Some(DoctorArea::Gating),
                false,
                String::new(),
                lines,
                retired,
            );
        }
        Err(error) => b.push_check(
            "gating",
            Some(DoctorArea::Gating),
            false,
            String::new(),
            vec![format!("tools gating: broken ({error})")],
            false,
        ),
    }
}

/// Rewrite the `tools:` block of `.nask/nask.yaml` with a normalized
/// gating config (doctor fix). Everything else in the file
/// re-serializes through `serde_yaml` — comments are NOT preserved (the
/// rewrite announces itself in doctor's output).
fn rewrite_nask_yaml_tools(
    vault: &Vault,
    normalized: &crate::tool_filter::ToolGatingConfig,
) -> Result<(), DoctorError> {
    let yaml_path = vault.root.join(".nask").join("nask.yaml");
    let text = fs::read_to_string(&yaml_path).map_err(crate::vault::VaultError::from)?;
    let mut root: serde_yaml::Value =
        serde_yaml::from_str(&text).map_err(|error| DoctorError::Message(error.to_string()))?;
    let tools_value = serde_yaml::to_value(normalized)
        .map_err(|error| DoctorError::Message(error.to_string()))?;
    match root.as_mapping_mut() {
        Some(mapping) => {
            mapping.insert(serde_yaml::Value::String("tools".to_string()), tools_value);
        }
        None => return Err(DoctorError::NaskYamlNotMapping),
    }
    let out_text =
        serde_yaml::to_string(&root).map_err(|error| DoctorError::Message(error.to_string()))?;
    // The canonical atomic writer (same-dir temp → sync_all → rename).
    crate::edit_batch::write_atomic(&yaml_path, &out_text)
        .map_err(|error| DoctorError::Message(error.to_string()))
}

/// The paths checks (configured docs/issues trees).
fn paths_checks(vault: &Vault, b: &mut ReportBuilder<'_>) {
    let docs_dir = vault.docs_dir();
    let issues_dir = vault.issues_dir();
    let docs_configured = vault.paths.docs.is_some()
        || std::env::var_os("NASK_DOCS_DIR")
            .is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    let issues_configured = vault.paths.issues.is_some()
        || std::env::var_os("NASK_ISSUES_DIR")
            .is_some_and(|v| !v.to_string_lossy().trim().is_empty());

    if docs_configured {
        let source = if std::env::var_os("NASK_DOCS_DIR")
            .is_some_and(|v| !v.to_string_lossy().trim().is_empty())
        {
            "NASK_DOCS_DIR"
        } else {
            "nask.yaml paths.docs"
        };
        let healthy = docs_dir.exists();
        let line = if healthy {
            format!("paths: docs ok ({}) [{}]", docs_dir.display(), source)
        } else {
            format!(
                "paths: docs MISSING ({}) [{}] — directory does not exist; create it or fix the \
                 config",
                docs_dir.display(),
                source
            )
        };
        b.push_check("paths-docs", None, healthy, line.clone(), vec![line], false);
    } else {
        b.push_info(
            "paths-docs",
            format!("paths: docs default ({})", docs_dir.display()),
        );
    }

    if issues_configured {
        let source = if std::env::var_os("NASK_ISSUES_DIR")
            .is_some_and(|v| !v.to_string_lossy().trim().is_empty())
        {
            "NASK_ISSUES_DIR"
        } else {
            "nask.yaml paths.issues"
        };
        let healthy = issues_dir.exists();
        let line = if healthy {
            format!("paths: issues ok ({}) [{}]", issues_dir.display(), source)
        } else {
            format!(
                "paths: issues MISSING ({}) [{}] — directory does not exist; create it or fix \
                 the config",
                issues_dir.display(),
                source
            )
        };
        b.push_check(
            "paths-issues",
            None,
            healthy,
            line.clone(),
            vec![line],
            false,
        );
    } else {
        b.push_info(
            "paths-issues",
            format!("paths: issues default ({})", issues_dir.display()),
        );
    }
}

/// The plain `[LAYOUT]` row of one finding: its detail, no occupancy claim.
fn layout_finding_row(finding: &issue::LayoutFinding) -> String {
    let detail = match finding.kind {
        issue::LayoutFindingKind::FlatLayout => {
            format!("expected issues/{}/", finding.status)
        }
        issue::LayoutFindingKind::DirStatusMismatch => format!(
            "in issues/{}/ but status is {}",
            finding
                .path
                .parent()
                .and_then(|p| p.file_name())
                .map_or_default(|n| n.to_string_lossy().to_string()),
            finding.status
        ),
    };
    format!("[LAYOUT] {}: {detail}", finding.path.display())
}

/// The residual rows of one layout pass: one per remaining finding — never
/// one per planned move, because a finding the plan cannot express (a file
/// that does not fully parse has no derivable destination) still has a row.
/// A finding whose planned destination is occupied states the refusal
/// (`nothing was moved`); one with no landable plan keeps the plain row.
/// Dry run and fix build their rows here with only the occupancy predicate
/// differing, so the two texts cannot drift.
fn layout_residual_rows(
    findings: &[issue::LayoutFinding],
    plan: &[(PathBuf, PathBuf)],
    occupied: &dyn Fn(&Path) -> bool,
) -> Vec<String> {
    let planned: std::collections::HashMap<&Path, &Path> = plan
        .iter()
        .map(|(source, destination)| (source.as_path(), destination.as_path()))
        .collect();
    findings
        .iter()
        .map(|finding| {
            let row = layout_finding_row(finding);
            planned
                .get(finding.path.as_path())
                .filter(|destination| occupied(destination))
                .map_or(row.clone(), |destination| {
                    format!(
                        "{row}; destination {} is occupied — nothing was moved. Decide which \
                         copy is authoritative, then re-run.",
                        destination.display()
                    )
                })
        })
        .collect()
}

/// Project the layout plan on `overlay` and build the rows the projection
/// leaves: the findings it cannot land, never the plan's leftovers alone — a
/// finding the plan cannot express keeps its row too.
///
/// ONE builder for the dry run's rows and the diagnose face's `fixable`, so
/// the two faces cannot disagree about what a fix run would repair. The
/// projection IS the fixpoint: a chain that the fix could land must plan
/// clean, so a movable `a → b, b → c` is never reported unfixable merely
/// because `b` starts occupied.
fn layout_projected_rows(
    findings: &[issue::LayoutFinding],
    planned: &[(PathBuf, PathBuf)],
    overlay: &mut issue::TreeOverlay,
) -> (issue::RepairProjection, Vec<String>) {
    let projection = issue::project_repair_plan(planned, overlay);
    let landed: HashSet<&Path> = projection
        .movable
        .iter()
        .map(|(from, _)| from.as_path())
        .collect();
    let remaining: Vec<issue::LayoutFinding> = findings
        .iter()
        .filter(|finding| !landed.contains(finding.path.as_path()))
        .cloned()
        .collect();
    let rows = layout_residual_rows(&remaining, planned, &|path| overlay.occupies(path));
    (projection, rows)
}

/// One misplaced docs-tree document the layout area moves: its source path,
/// its destination, and the candidate row naming both.
struct DocPlacementMove {
    source: PathBuf,
    destination: PathBuf,
    row: String,
}

/// One item of a placement scan: a candidate the layout repair can move,
/// or a residual row that needs no move (a register type outside its legal
/// set, or a candidate whose destination cannot be determined).
enum DocPlacementItem {
    Move(DocPlacementMove),
    Refusal(String),
}

impl DocPlacementItem {
    fn row(&self) -> &str {
        match self {
            Self::Move(movement) => &movement.row,
            Self::Refusal(row) => row,
        }
    }
}

/// The placement facts of the docs tree and the register for one scan.
struct DocPlacementScan {
    items: Vec<DocPlacementItem>,
}

impl DocPlacementScan {
    fn move_pairs(&self) -> Vec<(PathBuf, PathBuf)> {
        self.items
            .iter()
            .filter_map(|item| match item {
                DocPlacementItem::Move(movement) => {
                    Some((movement.source.clone(), movement.destination.clone()))
                }
                DocPlacementItem::Refusal(_) => None,
            })
            .collect()
    }

    fn plain_rows(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|item| item.row().to_string())
            .collect()
    }

    fn has_refusal(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item, DocPlacementItem::Refusal(_)))
    }

    /// The rows a projection leaves behind: every refusal row plus every
    /// candidate the projection could not land, its occupied destination
    /// stated in the existing wording.
    fn residual_rows(
        &self,
        vault: &Vault,
        projection: &issue::RepairProjection,
        overlay: &issue::TreeOverlay,
    ) -> Vec<String> {
        let landed: HashSet<&Path> = projection
            .movable
            .iter()
            .map(|(from, _)| from.as_path())
            .collect();
        let mut rows = Vec::new();
        for item in &self.items {
            match item {
                DocPlacementItem::Refusal(row) => rows.push(row.clone()),
                DocPlacementItem::Move(movement) => {
                    if landed.contains(movement.source.as_path()) {
                        continue;
                    }
                    if overlay.occupies(&movement.destination) {
                        rows.push(doc_placement_occupied_row(
                            &movement.row,
                            &walked_doc_display(vault, &movement.destination),
                        ));
                    } else {
                        rows.push(movement.row.clone());
                    }
                }
            }
        }
        rows
    }
}

/// The residual wording an occupied doc destination carries — the same
/// contract the issue-layout rows state.
fn doc_placement_occupied_row(row: &str, destination: &str) -> String {
    format!(
        "{row}; destination {destination} is occupied — nothing was moved. Decide which \
         copy is authoritative, then re-run."
    )
}

/// The row a register-type document outside its legal set carries: the
/// legal set is named and no repair is offered — the choice among legal
/// locations belongs to the user. `None` for a legal member and for a type
/// with no consumer-imposed location.
fn register_placement_row(display: &str, doc_type: &str, legal: &[String]) -> Option<String> {
    if legal.is_empty() || legal.iter().any(|location| location == display) {
        return None;
    }
    let remedy = if legal.len() == 1 {
        "there"
    } else {
        "to one of those locations"
    };
    Some(format!(
        "[LAYOUT] {display}: a document of type {doc_type} is placed by its consumer at {} \
         — no repair; move it {remedy}, or change its declared type",
        crate::config::register_legal_locations_phrase(legal),
    ))
}

/// Whether a doc move error must abort the layout area loudly rather than
/// become a residual row: a partial move or an I/O failure leaves the
/// tree's state unknown.
const fn doc_move_aborts(error: &doc::DocError) -> bool {
    matches!(
        error,
        doc::DocError::PartialMove(_)
            | doc::DocError::Io(_)
            | doc::DocError::Parse(parse::ParseError::Io(_))
    )
}

/// The vault-relative display of a docs destination: the walked graph
/// address (`docs/...`), never the resolved prefix a symlinked docs root
/// expands to.
fn walked_doc_display(vault: &Vault, destination: &Path) -> String {
    lint::display_path(vault, &doc::walked_spelling(vault, destination))
}

/// A document error restated for a layout row: an entry-path refusal whose
/// text is a predicate clause about the destination drops the error's own
/// destination self-label and rename-verb phrasing and reads as a statement
/// about `subject`; every other error — a noun phrase such as an invalid
/// category, a config error, or a precondition — stays verbatim.
fn doc_refusal_detail(error: &doc::DocError, subject: &str) -> String {
    let doc::DocError::EntryPath { path, reason } = error else {
        return error.to_string();
    };
    let Some(clause) = reason
        .strip_prefix("destination ")
        .and_then(|rest| rest.strip_prefix(path.as_str()))
        .and_then(|rest| rest.strip_prefix(' '))
    else {
        return reason.clone();
    };
    let clause = clause.replace(", then rename it again", "").replace(
        "so the explicit destination carries a number",
        "so the file name carries a number",
    );
    if clause.starts_with(|character: char| character.is_ascii_lowercase()) {
        format!("{subject} {clause}")
    } else {
        clause
    }
}

/// The candidate row of one misplaced document: the document, its current
/// path, the base its type belongs under and the computed destination.
fn doc_placement_row(
    vault: &Vault,
    source: &Path,
    destination: &Path,
    doc_type: &str,
    base: &Path,
) -> String {
    format!(
        "[LAYOUT] {}: a document of type {doc_type} belongs under {}/ — destination {}",
        lint::display_path(vault, source),
        lint::display_path(vault, base),
        walked_doc_display(vault, destination),
    )
}

/// The non-empty frontmatter `type` a parsed document declares.
fn doc_type_of(document: &Document) -> Option<&str> {
    document
        .frontmatter
        .as_ref()
        .and_then(|frontmatter| frontmatter.get(Value::String("type".to_string())))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

/// Scan the docs tree and the register for placement facts: docs-tree
/// documents whose declared type carries a placement, and register-type
/// documents (docs-tree or registered) outside their legal set.
fn scan_doc_placements(vault: &Vault) -> Result<DocPlacementScan, DoctorError> {
    let register = crate::target::RegisterSnapshot::load(vault);
    let placement = register.placement();
    let mut items = Vec::new();
    let mut docs = doctor_doc_paths(vault)?;
    docs.retain(|path| {
        register.membership(vault, path) != crate::target::RegisterMembership::Registered
    });
    for path in docs {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(document) = Document::parse(&text) else {
            continue;
        };
        let Some(doc_type) = doc_type_of(&document) else {
            continue;
        };
        let display = lint::display_path(vault, &path);
        if let Some(legal) = crate::config::register_doc_type_legal_locations(vault, doc_type) {
            if let Some(row) = register_placement_row(&display, doc_type, &legal) {
                items.push(DocPlacementItem::Refusal(row));
            }
            continue;
        }
        let Some(base) = placement.dir(doc_type) else {
            continue;
        };
        let Some(file_name) = path.file_name().map(PathBuf::from) else {
            continue;
        };
        let address = doc::graph_address(vault, &path);
        let category = document
            .frontmatter
            .as_ref()
            .and_then(|frontmatter| frontmatter.get(Value::String("category".to_string())))
            .and_then(Value::as_str)
            .map(str::to_string);
        let (directory, _) = match doc::placement_directory(
            vault,
            &address,
            doc_type,
            Some(&base),
            category.as_deref(),
        ) {
            Ok(resolved) => resolved,
            Err(error) if doc_move_aborts(&error) => return Err(DoctorError::Doc(error)),
            Err(error) => {
                items.push(DocPlacementItem::Refusal(format!(
                    "[LAYOUT] {display}: a document of type {doc_type} belongs under {}/ \
                     — no move: {}",
                    lint::display_path(vault, &base),
                    doc_refusal_detail(&error, "the destination directory"),
                )));
                continue;
            }
        };
        let destination = directory.join(file_name);
        if doc::same_destination(&destination, &path) {
            continue;
        }
        let row = doc_placement_row(vault, &path, &destination, doc_type, &base);
        if doc_type == "adr" {
            match doc::adr_explicit_path_identity(vault, &path, &destination, doc_type) {
                Ok(_) => {}
                Err(error) if doc_move_aborts(&error) => return Err(DoctorError::Doc(error)),
                Err(error) => {
                    items.push(DocPlacementItem::Refusal(format!(
                        "{row}; refused: {}",
                        doc_refusal_detail(&error, "the document"),
                    )));
                    continue;
                }
            }
        }
        items.push(DocPlacementItem::Move(DocPlacementMove {
            source: path,
            destination,
            row,
        }));
    }
    for (key, declared_type) in crate::target::resolvable_register_keys_with(vault, &register) {
        let Some(legal) = crate::config::register_doc_type_legal_locations(vault, &declared_type)
        else {
            continue;
        };
        if let Some(row) = register_placement_row(&key, &declared_type, &legal) {
            items.push(DocPlacementItem::Refusal(row));
        }
    }
    Ok(DocPlacementScan { items })
}

/// One docs placement repair run's outcome: the landed moves and the
/// residual rows the final state carries.
struct DocPlacementFixOutcome {
    moved: Vec<(PathBuf, PathBuf)>,
    rows: Vec<String>,
}

/// Apply one misplaced document's move through the rename transaction: the
/// placement resolver already guarded and resolved the docs-route
/// destination, so the transaction receives that resolved path directly
/// instead of re-reading the walked docs root through the explicit-path
/// guard.
fn apply_doc_placement_move(
    vault: &Vault,
    source: &Path,
    destination: &Path,
) -> Result<(), doc::DocError> {
    let old_rel = doc::graph_address(vault, source);
    let current = doc::read_doc(vault, &old_rel)?;
    let version = current.version();
    doc::doc_rename_checked_to_resolved_docs_destination(vault, &old_rel, destination, &version)
        .map(|_| ())
}

/// Repair docs placement to its fixpoint: project the candidates over
/// occupancy, apply the movable ones one transaction at a time in fixpoint
/// order, re-derive the plan after each landed move, and leave the rows the
/// final state carries.
fn fix_doc_placements(vault: &Vault) -> Result<DocPlacementFixOutcome, DoctorError> {
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut refused: std::collections::BTreeMap<PathBuf, String> =
        std::collections::BTreeMap::new();
    let mut scan = scan_doc_placements(vault)?;
    let bound = scan.move_pairs().len().saturating_add(1);
    let mut pass = 0usize;
    loop {
        let active: Vec<&DocPlacementMove> = scan
            .items
            .iter()
            .filter_map(|item| match item {
                DocPlacementItem::Move(movement) if !refused.contains_key(&movement.source) => {
                    Some(movement)
                }
                _ => None,
            })
            .collect();
        if active.is_empty() {
            break;
        }
        pass += 1;
        if pass > bound {
            return Err(DoctorError::Message(format!(
                "doctor layout placement repair did not converge within {bound} passes"
            )));
        }
        let pairs: Vec<(PathBuf, PathBuf)> = active
            .iter()
            .map(|movement| (movement.source.clone(), movement.destination.clone()))
            .collect();
        let mut overlay = issue::TreeOverlay::default();
        let projection = issue::project_repair_plan(&pairs, &mut overlay);
        let mut landed_any = false;
        for (source, destination) in &projection.movable {
            let Some(movement) = active.iter().find(|movement| movement.source == *source) else {
                continue;
            };
            match apply_doc_placement_move(vault, source, destination) {
                Ok(()) => {
                    moved.push((source.clone(), doc::walked_spelling(vault, destination)));
                    landed_any = true;
                    break;
                }
                Err(error) if doc_move_aborts(&error) => {
                    return Err(DoctorError::Doc(error));
                }
                Err(error) => {
                    let row = match &error {
                        doc::DocError::Exists(_) => doc_placement_occupied_row(
                            &movement.row,
                            &walked_doc_display(vault, destination),
                        ),
                        _ => format!(
                            "{}; not moved: {}",
                            movement.row,
                            doc_refusal_detail(&error, "the document"),
                        ),
                    };
                    refused.insert(source.clone(), row);
                }
            }
        }
        if !landed_any {
            break;
        }
        scan = scan_doc_placements(vault)?;
    }
    let final_scan = scan_doc_placements(vault)?;
    let mut rows = Vec::new();
    for item in &final_scan.items {
        match item {
            DocPlacementItem::Refusal(row) => rows.push(row.clone()),
            DocPlacementItem::Move(movement) => {
                if let Some(refusal) = refused.get(&movement.source) {
                    rows.push(refusal.clone());
                } else if issue::is_occupied(&movement.destination) {
                    rows.push(doc_placement_occupied_row(
                        &movement.row,
                        &walked_doc_display(vault, &movement.destination),
                    ));
                } else {
                    rows.push(movement.row.clone());
                }
            }
        }
    }
    Ok(DocPlacementFixOutcome { moved, rows })
}

/// The layout check + moves/scaffold repairs (area `layout`).
///
/// `projected` is the run's ONE simulated tree. A dry run lands its projected
/// moves on it, so the next area's projection starts from the tree this one
/// ends on; a fix leaves it untouched, because it mutates the real tree and
/// every later area reads that.
#[expect(
    clippy::too_many_lines,
    reason = "one flat sequence: issue layout, docs placement, and status-dir scaffolding over the shared projection"
)]
fn layout_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    all_docs: &mut Vec<PathBuf>,
    hooks: &issue::RepairHooks<'_>,
    projected: &mut issue::TreeOverlay,
) -> Result<(), DoctorError> {
    let findings = issue::layout_findings(vault)?;
    let planned = issue::layout_move_plan(vault, &findings)?;
    let doc_scan = scan_doc_placements(vault)?;

    if !b.fix() {
        // A fix run's verdict is the projected fixpoint, so the diagnose
        // face derives `fixable` from the same projection the dry run
        // reports: a finding the plan cannot express, a candidate whose
        // destination the projection cannot land on, or a register-type
        // refusal is not repairable. The rows stay the plain findings —
        // nothing was attempted.
        let mut rows: Vec<String> = findings.iter().map(layout_finding_row).collect();
        rows.extend(doc_scan.plain_rows());
        let healthy = rows.is_empty();
        let (_, projected_rows) =
            layout_projected_rows(&findings, &planned, &mut issue::TreeOverlay::default());
        let doc_pairs = doc_scan.move_pairs();
        let doc_projection =
            issue::project_repair_plan(&doc_pairs, &mut issue::TreeOverlay::default());
        let docs_fixable = doc_projection.residual.is_empty() && !doc_scan.has_refusal();
        b.push_check(
            "layout",
            Some(DoctorArea::Layout),
            healthy,
            "layout: ok".to_string(),
            rows,
            projected_rows.is_empty() && docs_fixable,
        );
    } else if b.dry_run() {
        // The projection IS the fixpoint: a chain that the fix could land
        // must plan clean, so a movable `a → b, b → c` is never reported
        // unfixable merely because `b` starts occupied. The landed moves go
        // onto the shared simulated tree, so the next area projects against
        // the tree this one ends on.
        let (issue_projection, mut rows) = layout_projected_rows(&findings, &planned, projected);
        for (from, to) in &issue_projection.movable {
            b.push_repair(
                Some(DoctorArea::Layout),
                format!("layout: would move {} to {}", from.display(), to.display()),
            );
        }
        let doc_pairs = doc_scan.move_pairs();
        let doc_projection = issue::project_repair_plan(&doc_pairs, projected);
        for (from, to) in &doc_projection.movable {
            let walked_to = doc::walked_spelling(vault, to);
            b.push_repair(
                Some(DoctorArea::Layout),
                format!(
                    "layout: would move {} to {}",
                    from.display(),
                    walked_to.display()
                ),
            );
            // Later areas read the tree this projection ends on: a moved
            // document is listed at its walked post-move address, and the
            // overlay resolves that address to the bytes still on disk at
            // the source, so a dry run reports the same paths a fix leaves.
            if let Some(slot) = all_docs.iter_mut().find(|path| *path == from) {
                *slot = walked_to;
            }
        }
        rows.extend(doc_scan.residual_rows(vault, &doc_projection, projected));
        let healthy = rows.is_empty();
        b.push_check(
            "layout",
            Some(DoctorArea::Layout),
            healthy,
            "layout: ok".to_string(),
            rows,
            healthy,
        );
    } else {
        let outcome = issue::fix_layout_hooked(vault, hooks)?;
        for (from, to) in &outcome.moved {
            b.push_repair(
                Some(DoctorArea::Layout),
                format!("layout: moved {} to {}", from.display(), to.display()),
            );
        }
        let doc_outcome = fix_doc_placements(vault)?;
        for (from, to) in &doc_outcome.moved {
            b.push_repair(
                Some(DoctorArea::Layout),
                format!("layout: moved {} to {}", from.display(), to.display()),
            );
        }
        if !outcome.moved.is_empty() || !doc_outcome.moved.is_empty() {
            // The repairs moved files; re-walk the tree so later passes
            // see live paths.
            all_docs.clear();
            all_docs.extend(doctor_doc_paths(vault)?);
            all_docs.extend(index::markdown_files(vault, &vault.issues_dir())?);
        }
        // The verdict is the residual state, never "a repair ran": an
        // occupied destination leaves the finding, a planning refusal keeps
        // its row, and a finding the plan cannot express keeps its row.
        // Both make the run exit 1.
        let remaining = issue::layout_findings(vault)?;
        let plan = issue::layout_move_plan(vault, &remaining)?;
        let mut rows = layout_residual_rows(&remaining, &plan, &issue::is_occupied);
        rows.extend(doc_outcome.rows);
        let healthy = rows.is_empty();
        b.push_check(
            "layout",
            Some(DoctorArea::Layout),
            healthy,
            "layout: ok".to_string(),
            rows,
            healthy,
        );
    }

    // Per-machine status-dir scaffolding: `fix`
    // materialises ONLY the vault machine's reachable status dirs that are
    // missing (plus their `.gitkeep` markers), listing each creation
    // loudly. Existing directories are never pruned. A dry run PLANS the
    // same list through the read-only planner and writes nothing.
    if b.fix() && b.dry_run() {
        for path in issue::missing_issue_layout_entries(vault, None)? {
            b.push_repair(
                Some(DoctorArea::Layout),
                format!("layout: would create {}", path.display()),
            );
        }
    } else if b.fix() {
        match issue::ensure_issue_layout_reporting(vault, None) {
            Ok(created) => {
                for path in created {
                    b.push_repair(
                        Some(DoctorArea::Layout),
                        format!("layout: created {}", path.display()),
                    );
                }
            }
            Err(error) => {
                b.push_check(
                    "layout-scaffold",
                    Some(DoctorArea::Layout),
                    false,
                    String::new(),
                    vec![format!("layout scaffold: failed ({error})")],
                    false,
                );
            }
        }
    }
    Ok(())
}

/// The plain `[SLUG]` row of one planned rename.
fn slug_row(from: &Path, to: &Path) -> String {
    format!(
        "[SLUG] {}: legacy id-only stem; target {}",
        from.display(),
        to.display()
    )
}

/// The residual `[SLUG]` rows: a candidate whose destination is occupied
/// states the refusal (`nothing was renamed`); one still pending for any
/// other reason keeps the plain row. Dry run and fix build their rows here
/// with only the occupancy predicate differing, so the two texts cannot
/// drift.
fn slug_residual_rows(
    residual: &[(PathBuf, PathBuf)],
    occupied: &dyn Fn(&Path) -> bool,
) -> Vec<String> {
    residual
        .iter()
        .map(|(from, to)| {
            let row = slug_row(from, to);
            if occupied(to) {
                format!(
                    "{row} is occupied — nothing was renamed. Decide which copy is \
                     authoritative, then re-run."
                )
            } else {
                row
            }
        })
        .collect()
}

/// The slug migration check + repair (area `slugs`).
///
/// `projected` is the run's shared simulated tree: a dry run enumerates the
/// candidates from it, so a layout projection has already relocated them to
/// the directories the fix will leave them in, and lands its own projected
/// renames on it so the areas after slugs read the tree this one ends on.
/// Fix mode leaves it untouched — the real tree carries the same
/// information.
fn slugs_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    hooks: &issue::RepairHooks<'_>,
    projected: &mut issue::TreeOverlay,
) -> Result<(), DoctorError> {
    let candidates = issue::slug_migration_candidates_in(vault, projected)?;
    let plain_rows: Vec<String> = candidates
        .iter()
        .map(|(from, to)| slug_row(from, to))
        .collect();
    if !b.fix() {
        // `fixable` is the projection's verdict, never a literal: a
        // candidate the projected fixpoint cannot land is not repairable.
        let mut overlay = issue::TreeOverlay::default();
        let projection = issue::project_repair_plan(&candidates, &mut overlay);
        let fixable =
            slug_residual_rows(&projection.residual, &|path| overlay.occupies(path)).is_empty();
        let healthy = plain_rows.is_empty();
        b.push_check(
            "slugs",
            Some(DoctorArea::Slugs),
            healthy,
            "slugs: ok".to_string(),
            plain_rows,
            fixable,
        );
        return Ok(());
    }
    if b.dry_run() {
        // The landings go on the run's shared simulated tree, so the areas
        // after slugs — the index's freshness decision among them — read
        // the tree the fix will leave. A local clone would hide a
        // slugs-only projection from every later area.
        let projection = issue::project_repair_plan(&candidates, projected);
        for (from, to) in &projection.movable {
            b.push_repair(
                Some(DoctorArea::Slugs),
                format!(
                    "slug-migration: would rename {} to {}",
                    from.display(),
                    to.display()
                ),
            );
        }
        let rows = slug_residual_rows(&projection.residual, &|path| projected.occupies(path));
        let healthy = rows.is_empty();
        b.push_check(
            "slugs",
            Some(DoctorArea::Slugs),
            healthy,
            "slugs: ok".to_string(),
            rows,
            healthy,
        );
        return Ok(());
    }
    let outcome = issue::fix_slug_migration_hooked(vault, hooks)?;
    for (from, to) in &outcome.moved {
        b.push_repair(
            Some(DoctorArea::Slugs),
            format!("slug-migration: {} -> {}", from.display(), to.display()),
        );
    }
    // The verdict is the residual state, never "a repair ran".
    let remaining = issue::slug_migration_candidates(vault)?;
    let rows = slug_residual_rows(&remaining, &issue::is_occupied);
    let healthy = rows.is_empty();
    b.push_check(
        "slugs",
        Some(DoctorArea::Slugs),
        healthy,
        "slugs: ok".to_string(),
        rows,
        healthy,
    );
    Ok(())
}

/// The sections/conformance check + skeleton/backfill repairs (area
/// `sections`).
#[expect(
    clippy::too_many_lines,
    reason = "the conformance pass keeps the original flat check + repair + re-check sequence"
)]
fn sections_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    schema: Option<&DocSchema>,
    all_docs: &[PathBuf],
    foreign_doc_paths: &HashSet<PathBuf>,
    overlay: &issue::TreeOverlay,
    links: &lint::LinkLintContext,
) -> Result<(), DoctorError> {
    let conformance = vault.conformance_config();
    // (path, rule, message) — structured so the dry-run projection can
    // tell repairable missing-section findings from residual ones.
    let mut findings: Vec<(PathBuf, String, String)> = Vec::new();
    let mut backfill_candidates: Vec<PathBuf> = Vec::new();
    let mut normalized: Vec<PathBuf> = Vec::new();

    let targets: Vec<PathBuf> = if b.options.paths.is_empty() {
        all_docs.to_vec()
    } else {
        lint::resolve_targets(vault, b.options.paths)?
            .into_iter()
            .filter(|path| path.starts_with(vault.docs_dir()))
            .collect()
    };

    if let Some(schema) = schema
        && (conformance.sections != RuleSeverity::Silent
            || conformance.frontmatter != RuleSeverity::Silent
            || conformance.frontmatter_duplicate != RuleSeverity::Silent
            || conformance.frontmatter_style != RuleSeverity::Silent)
    {
        for path in &targets {
            if !path.starts_with(vault.docs_dir()) || foreign_doc_paths.contains(path) {
                continue;
            }
            let Ok(original) = fs::read_to_string(overlay.origin(path)) else {
                continue;
            };
            let mut text = original;
            if b.fix() && b.skeleton_only() {
                if b.dry_run() {
                    if let Some(report) = skeleton_preview(vault, overlay.origin(path))? {
                        b.push_repair(
                            Some(DoctorArea::Sections),
                            format!(
                                "conformance: would normalize {} (skeleton-only: {})",
                                path.display(),
                                skeleton_detail(&report)
                            ),
                        );
                        normalized.push(path.clone());
                    }
                } else if let Some(report) = normalize_doc_skeleton(vault, path)? {
                    b.push_repair(
                        Some(DoctorArea::Sections),
                        format!(
                            "conformance: skeleton-only: {} ({})",
                            path.display(),
                            skeleton_detail(&report)
                        ),
                    );
                    normalized.push(path.clone());
                    match fs::read_to_string(path) {
                        Ok(fresh) => text = fresh,
                        Err(error) => {
                            findings.push((
                                path.clone(),
                                "SECTIONS".to_string(),
                                format!("could not re-read after skeleton-only ({error})"),
                            ));
                            continue;
                        }
                    }
                }
            }
            // FRONTMATTER YAML-syntax findings run on the raw block, so
            // duplicate keys are reported even though they make the
            // mapping unparseable — record them before the parse gate.
            for finding in conformance::frontmatter_yaml_findings(&conformance, &text) {
                findings.push((path.clone(), finding.rule.to_string(), finding.message));
            }
            let Ok(parsed) = Document::parse(&text) else {
                continue;
            };
            let empty = Mapping::new();
            let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
            let doc_type = frontmatter
                .get(Value::String("type".to_string()))
                .and_then(Value::as_str)
                .unwrap_or("doc");
            let Some(spec) = schema.doc_types.get(doc_type) else {
                continue;
            };
            if spec.sections.is_empty()
                && spec
                    .fields
                    .values()
                    .all(|field| field.field_type.is_none() && field.enum_values.is_none())
            {
                continue;
            }
            for finding in conformance::check(
                schema,
                &conformance,
                &vault.doc_sections_config()?,
                doc_type,
                frontmatter,
                &text,
            ) {
                findings.push((path.clone(), finding.rule.to_string(), finding.message));
            }
            // The candidate set is computed in EVERY mode: it is both the
            // fix run's worklist and the `fixable` predicate's input, so
            // diagnose and dry-run must agree on what a fix would repair.
            if !normalized.contains(path)
                && conformance.sections != RuleSeverity::Silent
                && conformance::backfill_candidate(schema, doc_type, &text)
            {
                backfill_candidates.push(path.clone());
            }
        }
    }

    // The projection the dry run and the `fixable` face share: the same
    // pure backfill the fix runs, so a required section the type's template
    // skeleton cannot supply is never promised as a repair — or as the
    // index rebuild a repair implies. A fix run reads the real outcome
    // back, so it needs no projection.
    let unbackfillable: HashSet<PathBuf> = if b.fix() && !b.dry_run() {
        HashSet::new()
    } else {
        backfill_candidates
            .iter()
            .filter(|path| !backfill_would_write(vault, overlay.origin(path)))
            .cloned()
            .collect()
    };
    if b.fix() && !backfill_candidates.is_empty() {
        let mut backfilled = 0usize;
        let mut backfill_failures: Vec<PathBuf> = Vec::new();
        for path in &backfill_candidates {
            if b.dry_run() {
                if unbackfillable.contains(path) {
                    continue;
                }
                b.push_repair(
                    Some(DoctorArea::Sections),
                    format!(
                        "conformance: would backfill missing sections in {}",
                        path.display()
                    ),
                );
                continue;
            }
            match backfill_doc_sections(vault, path) {
                Ok(true) => backfilled += 1,
                Ok(false) => {
                    // The missing section exists in the manifest but not
                    // in the template skeleton (or a templated declaration
                    // could not resolve): there is nothing to insert.
                    // Report it instead of silently dropping the finding —
                    // the doc is still non-conformant.
                    let unresolved_reason = fs::read_to_string(path).ok().and_then(|text| {
                        let parsed = Document::parse(&text).ok()?;
                        let empty = Mapping::new();
                        let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
                        let doc_type = frontmatter
                            .get(Value::String("type".to_string()))
                            .and_then(Value::as_str)?;
                        backfill_report_for_text(vault, doc_type, &text)
                            .ok()?
                            .unresolved
                            .first()
                            .map(conformance::UnresolvedSection::message)
                    });
                    let message = unresolved_reason.map_or_else(
                        || {
                            "could not backfill missing sections (template skeleton lacks them)"
                                .to_string()
                        },
                        |reason| format!("could not backfill missing sections: {reason}"),
                    );
                    findings.push((path.clone(), "SECTIONS".to_string(), message));
                    backfill_failures.push(path.clone());
                }
                Err(error) => {
                    findings.push((
                        path.clone(),
                        "SECTIONS".to_string(),
                        format!("backfill failed ({error})"),
                    ));
                    backfill_failures.push(path.clone());
                }
            }
        }
        if backfilled > 0 {
            b.push_repair(
                Some(DoctorArea::Sections),
                format!("conformance: backfilled sections in {backfilled} doc(s)"),
            );
        }
        // Re-run the conformance checks on the rewritten docs: the
        // backfill only inserts missing required sections, so findings
        // it did not repair (empty-section warnings, FRONTMATTER type
        // errors) must survive.
        if let Some(schema) = schema {
            for path in &backfill_candidates {
                if backfill_failures.contains(path) {
                    continue;
                }
                let Ok(text) = fs::read_to_string(overlay.origin(path)) else {
                    continue;
                };
                let Ok(parsed) = Document::parse(&text) else {
                    continue;
                };
                let empty = Mapping::new();
                let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
                let doc_type = frontmatter
                    .get(Value::String("type".to_string()))
                    .and_then(Value::as_str)
                    .unwrap_or("doc");
                let fresh = conformance::check(
                    schema,
                    &conformance,
                    &vault.doc_sections_config()?,
                    doc_type,
                    frontmatter,
                    &text,
                );
                findings.retain(|(stale, _, _)| stale != path);
                for finding in fresh {
                    findings.push((path.clone(), finding.rule.to_string(), finding.message));
                }
            }
        }
    }

    // ADR identity (report-only): an `adr`-typed document whose file name
    // carries no ADR number. The repair is the rename verb, never a doctor
    // fix, so the row stays residual. Computed after the backfill
    // re-check: that pass replaces each rewritten doc's conformance
    // findings and must not drop an identity row the re-check cannot
    // repair.
    if conformance.adr_identity != RuleSeverity::Silent {
        for path in &targets {
            if !path.starts_with(vault.docs_dir()) || foreign_doc_paths.contains(path) {
                continue;
            }
            let display = lint::display_path(vault, overlay.origin(path));
            let Some(claim) = links.adr_claims.get(&display) else {
                continue;
            };
            if claim.declared_type.as_deref() == Some("adr") && claim.name_number.is_none() {
                findings.push((
                    path.clone(),
                    "ADR-IDENTITY".to_string(),
                    lint::adr_unnumbered_message(&display),
                ));
            }
        }
    }

    // Repairable = every finding is a missing-required-section finding
    // whose doc is a backfill candidate the projection can actually insert
    // into (a fix run would repair them).
    let fixable = !findings.is_empty()
        && findings.iter().all(|(path, rule, message)| {
            rule == "SECTIONS"
                && message.starts_with("missing required section")
                && backfill_candidates.contains(path)
                && !unbackfillable.contains(path)
        });
    let healthy = findings.is_empty();
    let rows: Vec<String> = findings
        .iter()
        .map(|(path, rule, message)| format!("[{rule}] {}: {message}", path.display()))
        .collect();
    b.push_check(
        "conformance",
        Some(DoctorArea::Sections),
        healthy,
        "conformance: ok".to_string(),
        rows,
        fixable,
    );
    Ok(())
}

/// The per-file report of a `doctor fix --skeleton-only` write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkeletonNormalization {
    /// Section titles whose template-verbatim content was stripped.
    pub stripped: Vec<String>,
    /// Lines removed across the stripped sections (evidence counter).
    pub lines_removed: usize,
    /// Required section headings inserted by the skeleton backfill.
    pub backfilled: Vec<String>,
}

/// The human detail of a skeleton normalization report.
fn skeleton_detail(report: &SkeletonNormalization) -> String {
    let stripped = if report.stripped.is_empty() {
        "none".to_string()
    } else {
        report.stripped.join(", ")
    };
    if report.backfilled.is_empty() {
        format!(
            "stripped {} line(s) from {} section(s): {stripped}",
            report.lines_removed,
            report.stripped.len(),
        )
    } else {
        format!(
            "stripped {} line(s) from {} section(s): {stripped}; backfilled {} heading(s): {}",
            report.lines_removed,
            report.stripped.len(),
            report.backfilled.len(),
            report.backfilled.join(", ")
        )
    }
}

/// Compute the skeleton-only normalization of a doc WITHOUT writing it —
/// the dry-run preview. `Ok(None)` when there is nothing to change.
fn skeleton_preview(
    vault: &Vault,
    path: &Path,
) -> Result<Option<SkeletonNormalization>, DoctorError> {
    let text = fs::read_to_string(path)?;
    let parsed = Document::parse(&text)?;
    let empty = Mapping::new();
    let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
    let doc_type = frontmatter
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
        .ok_or(DoctorError::MissingType)?;
    let schema = doc::load_schema(vault)?;
    let Ok(source) = template::resolve_template(vault, doc_type) else {
        return Ok(None);
    };
    // An unresolved templated declaration means the repair cannot safely
    // normalize anything: the conformance check reports the reason, and
    // the document is left byte-identical.
    if !conformance::unresolved_sections(&schema, doc_type, &text).is_empty() {
        return Ok(None);
    }
    let mut current = text.clone();
    let mut stripped = Vec::new();
    let mut lines_removed = 0usize;
    if let Some(strip) = conformance::strip_template_prose(&schema, doc_type, &current, &source) {
        stripped = strip.sections;
        lines_removed = strip.lines_removed;
        current = strip.text;
    }
    let old_headings: Vec<String> = parse::flat_headings(&Document::parse(&current)?.body)
        .iter()
        .map(|heading| heading.title.clone())
        .collect();
    let mut backfilled = Vec::new();
    if let Some(rewritten) =
        conformance::backfill_missing_sections(&schema, doc_type, &current, &source)
    {
        backfilled = parse::flat_headings(&Document::parse(&rewritten)?.body)
            .iter()
            .map(|heading| heading.title.clone())
            .filter(|title| {
                !old_headings
                    .iter()
                    .any(|old| old.eq_ignore_ascii_case(title))
            })
            .collect();
        current = rewritten;
    }
    if current == text {
        return Ok(None);
    }
    Ok(Some(SkeletonNormalization {
        stripped,
        lines_removed,
        backfilled,
    }))
}

/// Normalize the doc at `path` to skeleton-only in one managed write:
/// strip template-verbatim placeholder content from its declared
/// sections ([`conformance::strip_template_prose`]) and backfill the
/// missing required sections as bare headings
/// ([`conformance::backfill_missing_sections`]). User content and the
/// managed sections (`## Related`/`## History`/`## Comments`) are never
/// touched. Returns `Ok(None)` when there is nothing to change.
///
/// # Errors
///
/// The doc read/parse/write errors.
pub fn normalize_doc_skeleton(
    vault: &Vault,
    path: &Path,
) -> Result<Option<SkeletonNormalization>, DoctorError> {
    refuse_registered_repair(vault, path)?;
    let text = fs::read_to_string(path)?;
    let parsed = Document::parse(&text)?;
    let empty = Mapping::new();
    let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
    let doc_type = frontmatter
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
        .ok_or(DoctorError::MissingType)?;
    let schema = doc::load_schema(vault)?;
    let Ok(source) = template::resolve_template(vault, doc_type) else {
        return Ok(None);
    };
    // An unresolved templated declaration means the repair cannot safely
    // normalize anything: the conformance check reports the reason, and
    // the document is left byte-identical.
    if !conformance::unresolved_sections(&schema, doc_type, &text).is_empty() {
        return Ok(None);
    }
    let mut current = text.clone();
    let mut stripped = Vec::new();
    let mut lines_removed = 0usize;
    if let Some(strip) = conformance::strip_template_prose(&schema, doc_type, &current, &source) {
        stripped = strip.sections;
        lines_removed = strip.lines_removed;
        current = strip.text;
    }
    let old_headings: Vec<String> = parse::flat_headings(&Document::parse(&current)?.body)
        .iter()
        .map(|heading| heading.title.clone())
        .collect();
    let mut backfilled = Vec::new();
    if let Some(rewritten) =
        conformance::backfill_missing_sections(&schema, doc_type, &current, &source)
    {
        backfilled = parse::flat_headings(&Document::parse(&rewritten)?.body)
            .iter()
            .map(|heading| heading.title.clone())
            .filter(|title| {
                !old_headings
                    .iter()
                    .any(|old| old.eq_ignore_ascii_case(title))
            })
            .collect();
        current = rewritten;
    }
    if current == text {
        return Ok(None);
    }
    // Write through the exact path (resolution step 1 is deterministic);
    // the canonical write refreshes the auto fields + History.
    doc::write_doc_text(vault, &path.display().to_string(), &current)?;
    Ok(Some(SkeletonNormalization {
        stripped,
        lines_removed,
        backfilled,
    }))
}

/// The pure backfill projection for one document text: the shared
/// report the fix, the dry run, and the `fixable` verdict all read.
fn backfill_report_for_text(
    vault: &Vault,
    doc_type: &str,
    text: &str,
) -> Result<conformance::BackfillOutcome, DoctorError> {
    let schema = doc::load_schema(vault)?;
    let source = template::resolve_template(vault, doc_type)?;
    Ok(conformance::backfill_missing_sections_report(
        &schema, doc_type, text, &source,
    ))
}

/// Backfill the missing required sections of the doc at `path` from its
/// type's template skeleton, written through the canonical write path
/// (auto fields + auto History entry recomputed). Returns `Ok(true)`
/// when sections were inserted, `Ok(false)` when there was nothing to
/// backfill (including an unresolved templated declaration).
///
/// # Errors
///
/// The doc read/parse/write errors.
pub fn backfill_doc_sections(vault: &Vault, path: &Path) -> Result<bool, DoctorError> {
    refuse_registered_repair(vault, path)?;
    let text = fs::read_to_string(path)?;
    let parsed = Document::parse(&text)?;
    let empty = Mapping::new();
    let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
    let doc_type = frontmatter
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
        .ok_or(DoctorError::MissingType)?;
    let report = backfill_report_for_text(vault, doc_type, &text)?;
    let Some(backfilled) = report.text else {
        return Ok(false);
    };
    if backfilled == text {
        return Ok(false);
    }
    // Write through the exact path (resolution step 1 is deterministic);
    // re-resolving by stem could write a same-filename doc elsewhere in
    // docs/ (stem re-resolution hazard).
    doc::write_doc_text(vault, &path.display().to_string(), &backfilled)?;
    Ok(true)
}

/// Whether the sections backfill would change `path`'s text: the pure
/// projection the fix's write runs ([`conformance::backfill_missing_sections`]
/// over the same template skeleton), so a dry run records the repair only
/// when it will happen. A required section the skeleton does not carry or
/// an unresolved templated declaration is reported by the fix, never
/// written; a read, parse, schema or template failure projects as "no
/// write" — the projection never promises a repair it cannot establish.
fn backfill_would_write(vault: &Vault, path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(parsed) = Document::parse(&text) else {
        return false;
    };
    let empty = Mapping::new();
    let frontmatter = parsed.frontmatter.as_ref().unwrap_or(&empty);
    let Some(doc_type) = frontmatter
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
    else {
        return false;
    };
    backfill_report_for_text(vault, doc_type, &text)
        .ok()
        .and_then(|report| report.text)
        .is_some_and(|next| next != text)
}

/// The templates check + legacy-flat move repair (area `templates`).
fn templates_check(vault: &Vault, b: &mut ReportBuilder<'_>, schema: Option<&DocSchema>) {
    let mut template_findings: Vec<String> = Vec::new();
    let findings = match template::legacy_flat_template_findings(vault) {
        Ok(findings) => findings,
        Err(error) => {
            template_findings.push(format!("templates: legacy check failed ({error:?})"));
            Vec::new()
        }
    };
    template_findings.extend(findings.iter().map(legacy_template_report));
    // Repairable legacy findings are the classifiable DocShadow /
    // IssueTemplate ones; Ambiguous/Unknown stay manual.
    let mut legacy_fixable = findings.iter().all(|finding| {
        matches!(
            finding.kind,
            template::LegacyFlatTemplateKind::DocShadow
                | template::LegacyFlatTemplateKind::IssueTemplate
        )
    }) && !findings.is_empty();
    if b.fix() && !findings.is_empty() {
        if b.dry_run() {
            for finding in &findings {
                b.push_unindexed_repair(
                    Some(DoctorArea::Templates),
                    format!(
                        "templates: would move {} (legacy flat)",
                        finding.path.display()
                    ),
                );
            }
            let healthy = template_findings.is_empty();
            b.push_check(
                "templates",
                Some(DoctorArea::Templates),
                healthy,
                "templates: ok".to_string(),
                std::mem::take(&mut template_findings),
                legacy_fixable,
            );
            return;
        }
        match template::fix_legacy_flat_templates(vault) {
            Ok(moves) => {
                for (from, to) in moves {
                    b.push_unindexed_repair(
                        Some(DoctorArea::Templates),
                        format!("templates: moved {} to {}", from.display(), to.display()),
                    );
                }
                // Re-report: only the unclassifiable (Unknown) files
                // remain — the moved ones are normalized.
                template_findings.clear();
                if let Ok(remaining) = template::legacy_flat_template_findings(vault) {
                    template_findings.extend(remaining.iter().map(legacy_template_report));
                    legacy_fixable = remaining.iter().all(|finding| {
                        matches!(
                            finding.kind,
                            template::LegacyFlatTemplateKind::DocShadow
                                | template::LegacyFlatTemplateKind::IssueTemplate
                        )
                    }) && !remaining.is_empty();
                }
            }
            Err(error) => {
                template_findings.push(format!("templates: fix failed ({error})"));
            }
        }
    }
    // Pairing checks run on the post-fix state.
    if let Some(schema) = schema {
        match template::template_pairing_findings(vault, schema) {
            Ok(pairing) => {
                for finding in &pairing {
                    template_findings.push(format!("[TEMPLATE] {finding}"));
                }
            }
            Err(error) => {
                template_findings.push(format!("templates: pairing check failed ({error:?})"));
            }
        }
    }
    let healthy = template_findings.is_empty();
    b.push_check(
        "templates",
        Some(DoctorArea::Templates),
        healthy,
        "templates: ok".to_string(),
        template_findings,
        legacy_fixable,
    );
}

/// Render one legacy flat template finding as a `[TEMPLATE]` report line.
fn legacy_template_report(finding: &template::LegacyFlatTemplateFinding) -> String {
    let detail = match finding.kind {
        template::LegacyFlatTemplateKind::DocShadow => format!(
            "legacy flat template — move to .nask/templates/docs/{}/{}.md (doctor fix does this)",
            finding.stem, finding.stem
        ),
        template::LegacyFlatTemplateKind::IssueTemplate => format!(
            "legacy flat template — move to .nask/templates/issues/{}.md (doctor fix does this)",
            finding.stem
        ),
        template::LegacyFlatTemplateKind::Ambiguous => {
            "legacy flat template — name matches both the doc and issue registries; move it \
             manually (doctor fix refuses to guess)"
                .to_string()
        }
        template::LegacyFlatTemplateKind::Unknown => format!(
            "legacy flat template — name matches no built-in template; move it to \
             .nask/templates/docs/{}/{}.md (doc template) or .nask/templates/issues/{}.md \
             (issue template) manually",
            finding.stem, finding.stem, finding.stem
        ),
    };
    format!("[TEMPLATE] {}: {detail}", finding.path.display())
}

/// The supersedes/related-issues and dependency-edge consistency checks
/// (cross-cutting, report-only). The supersedes check reports every
/// SUPERSEDE-* finding for the walked docs; the dependency check reports
/// non-self `blocked_by`/`blocks` cycles (multi-node cycles are legal
/// writes — this check is their visibility surface; self-edges are the
/// lint's report), each once on its minimal file-backed node.
fn link_checks(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    all_docs: &[PathBuf],
    overlay: &issue::TreeOverlay,
    links: &lint::LinkLintContext,
) -> Result<(), DoctorError> {
    let trashed: Vec<String> = crate::archive::trash_effective_records(vault)?
        .into_iter()
        .map(|record| record.id)
        .collect();
    let conformance = vault.conformance_config();
    let mut findings: Vec<String> = Vec::new();
    for path in all_docs {
        let display = lint::display_path(vault, path);
        let entity = links
            .entities
            .iter()
            .find(|entity| entity.path == display)
            .or_else(|| {
                let origin = overlay.origin(path);
                if origin == path {
                    return None;
                }
                let origin_display = lint::display_path(vault, origin);
                links
                    .entities
                    .iter()
                    .find(|entity| entity.path == origin_display)
            });
        let Some(entity) = entity else {
            continue;
        };
        for finding in lint::link_findings(links, &conformance, entity, &trashed) {
            if finding.rule.starts_with("SUPERSEDE") {
                findings.push(format!(
                    "[{}] {}: {}",
                    finding.rule,
                    path.display(),
                    finding.message
                ));
            }
        }
    }
    let healthy = findings.is_empty();
    b.push_check(
        "supersedes",
        None,
        healthy,
        "supersedes: ok".to_string(),
        findings,
        false,
    );

    // The dependency cycle check walks every file-backed entity (docs
    // and issues — the edges are issue-to-issue, but hand-edited doc
    // data is caught the same way the lint catches it).
    let mut cycles: Vec<String> = Vec::new();
    for entity in &links.entities {
        for finding in lint::link_findings(links, &conformance, entity, &trashed) {
            if finding.rule == "BLOCKED-CYCLE" {
                cycles.push(format!(
                    "[{}] {}: {}",
                    finding.rule,
                    vault.root.join(&entity.path).display(),
                    finding.message
                ));
            }
        }
    }
    let healthy = cycles.is_empty();
    b.push_check("deps", None, healthy, "deps: ok".to_string(), cycles, false);
    Ok(())
}

/// The archive config + compaction check/repair (area `archive`).
#[expect(
    clippy::too_many_lines,
    reason = "the archive check, retired-key repair, compaction, and ratio scan form one pass"
)]
fn archive_check(vault: &Vault, b: &mut ReportBuilder<'_>) -> Result<(), DoctorError> {
    // Retired keys first: they make every archive-config load fail, so the
    // repair must run before anything asks for the config, and the rows
    // must name the key and its route rather than echoing one config error.
    let retired = crate::archive::retired_archive_keys(
        &fs::read_to_string(vault.root.join(".nask").join("nask.yaml")).unwrap_or_default(),
    );
    if !retired.is_empty() {
        let mut rows: Vec<String> = retired
            .iter()
            .map(|key| {
                format!(
                    "archive config: archive.{} is retired — run nask vault doctor fix --only \
                     archive to remove it",
                    key.key
                )
            })
            .collect();
        if !b.fix() {
            b.push_check(
                "archive",
                Some(DoctorArea::Archive),
                false,
                "archive: ok".to_string(),
                rows,
                true,
            );
            return Ok(());
        }
        if b.dry_run() {
            let routes: Vec<Vec<&str>> =
                retired.iter().map(|key| vec!["archive", key.key]).collect();
            let borrowed: Vec<&[&str]> = routes.iter().map(Vec::as_slice).collect();
            let planned = match crate::config_edit::removal_candidate(vault, &borrowed) {
                Ok(Some(candidate)) => {
                    for key in &retired {
                        b.push_unindexed_repair(
                            Some(DoctorArea::Archive),
                            format!("archive config: would remove archive.{}", key.key),
                        );
                    }
                    // Preview the compaction the real run performs, against
                    // the config the removal would produce (a dry run writes
                    // nothing).
                    if let Ok(config) = crate::archive::ArchiveConfig::load_from_config(&candidate)
                    {
                        plan_archive_repairs(vault, b, &config, chrono::Utc::now())?;
                    }
                    true
                }
                Ok(None) => false,
                Err(error) => {
                    // The real run refuses the same plan, so the preview
                    // reports the refusal instead of a removal it would not
                    // perform.
                    b.push_unindexed_repair(
                        Some(DoctorArea::Archive),
                        format!("archive config: removing the retired keys would fail ({error})"),
                    );
                    false
                }
            };
            // The config stays broken, so the findings still name every
            // retired key.
            b.push_check(
                "archive",
                Some(DoctorArea::Archive),
                false,
                "archive: ok".to_string(),
                rows,
                planned,
            );
            return Ok(());
        }
        let routes: Vec<Vec<&str>> = retired.iter().map(|key| vec!["archive", key.key]).collect();
        let borrowed: Vec<&[&str]> = routes.iter().map(Vec::as_slice).collect();
        match crate::config_edit::remove_key_routes(vault, &borrowed) {
            Ok(removed) => {
                for route in &removed {
                    b.push_unindexed_repair(
                        Some(DoctorArea::Archive),
                        format!("archive config: removed {route}"),
                    );
                }
                // Fall through to the normal archive pass: one `fix` run
                // removes the keys AND reports/compacts the area, so a
                // second run is a real no-op.
            }
            Err(error) => {
                rows.push(format!(
                    "archive config: removing the retired keys failed ({error})"
                ));
                b.push_check(
                    "archive",
                    Some(DoctorArea::Archive),
                    false,
                    "archive: ok".to_string(),
                    rows,
                    true,
                );
                return Ok(());
            }
        }
    }
    let archive_config = match vault.archive_config() {
        Ok(config) => {
            if b.full {
                b.push_info(
                    "archive-config",
                    format!(
                        "archive config: ok (format: {}, archive_statuses: [{}])",
                        config.format,
                        config
                            .archive_statuses
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            }
            Some(config)
        }
        Err(error) => {
            b.push_check(
                "archive-config",
                Some(DoctorArea::Archive),
                false,
                String::new(),
                vec![format!("archive config: broken ({error})")],
                false,
            );
            None
        }
    };

    // The archive repair, then the report. `archive_state` is the one
    // predicate: the plan names what the fix will do, the fix performs the
    // same evaluation, and the rows below are computed from the state as it
    // stands afterwards.
    let now = chrono::Utc::now();
    if b.fix()
        && let Some(config) = &archive_config
    {
        if b.dry_run() {
            plan_archive_repairs(vault, b, config, now)?;
        } else {
            apply_archive_repairs(vault, b, config, now)?;
        }
    }
    let (rows, report_only) = archive_report_rows(vault, archive_config.as_ref(), now)?;
    let healthy = rows.is_empty();
    // Report-only rows survive any repair: no rewrite may launder a corrupt
    // line, split an indivisible record, seal a file whose ordinals are
    // spent, re-chunk a sealed segment, hydrate history, or lower a ratio
    // the retained deltas hold above the threshold. The repair clears a
    // current-file bound row only when the seal can bring the remainder
    // under the bound.
    let fixable = healthy || !report_only;
    b.push_check(
        "archive",
        Some(DoctorArea::Archive),
        healthy,
        "archive: ok".to_string(),
        rows,
        fixable,
    );
    Ok(())
}

/// The archive repair the real run would perform, as plan rows: the
/// compaction the shared trigger selects and the seal an over-bound current
/// needs.
///
/// The run compacts first and seals the post-compaction current, so the
/// seal half is planned against the chop's projection of the current file:
/// [`crate::archive::project_compaction_in_log`] yields both the rewrite
/// rows and the current file's post-chop text, and the seal layout is
/// computed over that text. The plan therefore names the segments the real
/// run creates, and names no seal a chop makes unnecessary.
///
/// The seal plan reads the vault's live archive config, so a dry run that
/// previews a retired-key removal reports the seal as failing until those
/// keys are gone.
fn plan_archive_repairs(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    config: &crate::archive::ArchiveConfig,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), DoctorError> {
    let state = crate::archive::archive_state(vault, config)?;
    for log in &state.logs {
        // The content the seal will pack: the chop's projection when this
        // run compacts, the file as it stands otherwise.
        let mut projected: Option<String> = None;
        if log.due() {
            match crate::archive::project_compaction_in_log(vault, &log.log) {
                Ok(projection) => {
                    for plan in &projection.plans {
                        b.push_repair(
                            Some(DoctorArea::Archive),
                            format!(
                                "archive compact: would compact {} ({} -> {} lines)",
                                plan.path.display(),
                                plan.before_lines,
                                plan.after_lines
                            ),
                        );
                    }
                    projected = projection.current;
                }
                Err(error) => b.push_unindexed_repair(
                    Some(DoctorArea::Archive),
                    format!(
                        "archive compact: {} would fail ({error})",
                        log.log.current().display()
                    ),
                ),
            }
        }
        let current = log.log.current();
        let plan = if let Some(text) = &projected {
            let bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
            if log.bound == 0 || bytes <= log.bound {
                continue;
            }
            crate::archive::plan_seal_text(vault, current, text, now)
        } else {
            let over =
                log.bound > 0 && fs::metadata(current).is_ok_and(|meta| meta.len() > log.bound);
            if !over {
                continue;
            }
            crate::archive::plan_seal(vault, current, now)
        };
        match plan {
            Ok(plan) if plan.seals_anything() => b.push_repair(
                Some(DoctorArea::Archive),
                format!(
                    "archive seal: would seal {} into {} segment(s) ({}) and keep {} line(s) \
                     ({} bytes) in the current",
                    current.display(),
                    plan.files.len(),
                    segment_names(&plan.files),
                    plan.remainder_lines,
                    plan.remainder_bytes
                ),
            ),
            Ok(_) => {}
            Err(error) => b.push_unindexed_repair(
                Some(DoctorArea::Archive),
                format!("archive seal: {} would fail ({error})", current.display()),
            ),
        }
    }
    Ok(())
}

/// Perform the archive repair: compact a log the shared trigger selects
/// (rewriting only the files whose lines change), then seal an over-bound
/// current file.
///
/// Compaction runs first so the seal packs tidied lines, and the current is
/// re-measured after it: a chop can bring the file under the bound and make
/// the seal unnecessary. The compaction half evaluates
/// [`crate::archive::ClosedLogState::due`] — findings, the set ratio,
/// superseded lines, or an over-bound file — so a clean snapshot-only log
/// whose superseded records the ratio never registers is still reclaimed. A
/// finding a rewrite cannot clear stays reported; the compaction simply
/// changes no line it cannot drop.
fn apply_archive_repairs(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    config: &crate::archive::ArchiveConfig,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), DoctorError> {
    let state = crate::archive::archive_state(vault, config)?;
    for log in &state.logs {
        if log.due() {
            match crate::archive::compact_closed_log(vault, &log.log) {
                Ok(reports) => {
                    for report in reports {
                        b.push_repair(
                            Some(DoctorArea::Archive),
                            format!(
                                "archive compact: {} ({} -> {} lines)",
                                report.path.display(),
                                report.before_lines,
                                report.after_lines
                            ),
                        );
                    }
                }
                Err(error) => b.push_repair(
                    Some(DoctorArea::Archive),
                    format!(
                        "archive compact: {} failed ({error})",
                        log.log.current().display()
                    ),
                ),
            }
        }
        let current = log.log.current();
        let Ok(meta) = fs::metadata(current) else {
            continue;
        };
        if log.bound == 0 || meta.len() <= log.bound {
            continue;
        }
        match crate::archive::seal_log(vault, current, now) {
            Ok(report) if report.sealed_anything() => b.push_repair(
                Some(DoctorArea::Archive),
                format!(
                    "archive seal: sealed {} into {} segment(s) ({}); {} line(s) / {} byte(s) \
                     moved",
                    current.display(),
                    report.files.len(),
                    segment_names(&report.files),
                    report.lines,
                    report.bytes,
                ),
            ),
            Ok(_) => {}
            Err(error) => b.push_repair(
                Some(DoctorArea::Archive),
                format!("archive seal: {} failed ({error})", current.display()),
            ),
        }
    }
    Ok(())
}

/// The comma-joined file names of `files`, for a plan/repair row.
fn segment_names(files: &[PathBuf]) -> String {
    files
        .iter()
        .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The report rows of the archive area and whether any of them is
/// report-only (a row no automatic repair can clear).
#[expect(
    clippy::too_many_lines,
    reason = "the five row families render in one ordered pass, so a row's position is stable"
)]
fn archive_report_rows(
    vault: &Vault,
    config: Option<&crate::archive::ArchiveConfig>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<String>, bool), DoctorError> {
    let Some(config) = config else {
        // A broken config still reports the structural findings it can see;
        // every one of them is report-only, and the config error has its own
        // row.
        let rows = crate::archive::archive_findings(vault)?
            .iter()
            .map(|finding| {
                format!(
                    "[ARCHIVE] {}:{}: {}",
                    finding.path.display(),
                    finding.line,
                    finding.detail
                )
            })
            .collect();
        return Ok((rows, true));
    };
    let state = crate::archive::archive_state(vault, config)?;
    let mut rows: Vec<String> = Vec::new();
    let mut report_only = false;
    // Stray names belong to no log: never read, and no repair touches them.
    for finding in &state.stray {
        rows.push(format!(
            "[ARCHIVE] {}:{}: {}",
            finding.path.display(),
            finding.line,
            finding.detail
        ));
        report_only = true;
    }
    for log in &state.logs {
        for finding in &log.findings {
            // A file-level bound breach is reported by the bound term below,
            // with the repair named; anything else is structural.
            if finding.is_repairable_bound_breach() {
                continue;
            }
            rows.push(format!(
                "[ARCHIVE] {}:{}: {}",
                finding.path.display(),
                finding.line,
                finding.detail
            ));
            report_only = true;
        }
    }
    for log in &state.logs {
        if log.ratio_due() {
            // The ratio counts every delta as non-canonical, and a
            // retained delta stays so after any chop. When the chop cannot
            // bring the set under the threshold, the row is a report, not
            // a repair: appending a snapshot for an id is what lowers it.
            let clears = crate::archive::dirty_ratio_after_compaction_in_log(&log.log)
                .is_ok_and(|ratio| ratio <= log.threshold);
            let route = if clears {
                "; run nask vault doctor fix to compact"
            } else {
                " — the retained deltas are permanently non-canonical, so compaction cannot \
                 clear this row; appending snapshots lowers it"
            };
            rows.push(format!(
                "[ARCHIVE] {}: dirty ratio {:.3} over the whole log set exceeds the compaction \
                 threshold ({:.3}){route}",
                log.log.current().display(),
                log.dirty_ratio,
                log.threshold
            ));
            if !clears {
                report_only = true;
            }
        }
    }
    for log in &state.logs {
        for path in &log.over_bound {
            let bytes = fs::metadata(path).map_or(0, |meta| meta.len());
            if path == log.log.current() {
                // The chop only drops lines, and the file's last line is
                // always retained by the fold, so a remainder that breaches
                // the bound pre-chop breaches it post-chop too: this plan
                // answers the same fixability question the repair will.
                let plan = crate::archive::plan_seal(vault, path, now);
                let repairable = plan
                    .as_ref()
                    .is_ok_and(|plan| plan.seals_anything() && plan.remainder_bytes <= log.bound);
                let mut row = format!(
                    "[ARCHIVE] {}: {bytes} bytes, over the {}-byte archive.segment.max_bytes \
                     bound; run nask vault doctor fix --only archive to seal it into ordered \
                     segments",
                    path.display(),
                    log.bound
                );
                if !repairable {
                    row.push_str(match plan {
                        Ok(plan) if plan.seals_anything() => {
                            " (the seal cannot bring the file under the bound: the remainder \
                             still exceeds it — a JSONL record cannot be split; raise \
                             archive.segment.max_bytes or set it to 0)"
                        }
                        Ok(_) => {
                            " (nothing can be sealed here — this month's 999-segment name \
                             space is spent: raise archive.segment.max_bytes or set it to 0)"
                        }
                        Err(_) => {
                            " (the seal cannot be planned while a line does not parse — see \
                             the findings above)"
                        }
                    });
                    report_only = true;
                }
                rows.push(row);
            } else {
                rows.push(format!(
                    "[ARCHIVE] {}: {bytes} bytes, over the {}-byte archive.segment.max_bytes \
                     bound; a sealed segment is never re-chunked, so raise \
                     archive.segment.max_bytes (or set it to 0) to clear this row",
                    path.display(),
                    log.bound
                ));
                report_only = true;
            }
        }
    }
    for log in &state.logs {
        if log.residue.is_empty() {
            continue;
        }
        let statuses = log
            .residue
            .iter()
            .map(|(_, status)| status.to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        let example = log.residue.first().map_or_default(|(id, _)| id.as_str());
        rows.push(format!(
            "[ARCHIVE] {}: {} archived record(s) carry a status outside \
             archive.archive_statuses (stored: {statuses}) — historical residue, not an \
             eviction; recover one with nask vault archive hydrate {example}",
            log.log.current().display(),
            log.residue.len()
        ));
        report_only = true;
    }
    Ok((rows, report_only))
}

/// The subtask consistency check (cross-cutting, report-only).
fn subtask_check(b: &mut ReportBuilder<'_>, parsed_issues: &[(PathBuf, issue::Issue)]) {
    let rows: Vec<String> = parsed_issues
        .iter()
        .filter(|(_, parsed)| parsed.status == IssueStatus::Closed)
        .filter_map(|(path, parsed)| {
            let items = subtask::subtasks(&parsed.body)?;
            let unchecked = subtask::unchecked_count(&items);
            (unchecked > 0).then(|| {
                format!(
                    "[SUBTASKS] {}: closed with {unchecked} unchecked subtask(s)",
                    path.display()
                )
            })
        })
        .collect();
    let healthy = rows.is_empty();
    b.push_check(
        "subtasks",
        None,
        healthy,
        "subtask consistency: ok".to_string(),
        rows,
        false,
    );
}

/// The issue type/hierarchy consistency check (cross-cutting,
/// report-only).
fn type_hierarchy_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    parsed_issues: &[(PathBuf, issue::Issue)],
) {
    let mut rows: Vec<String> = Vec::new();
    let type_machine = match vault.type_machine() {
        Ok(machine) => Some(machine),
        Err(error) => {
            b.push_check(
                "type-machine",
                None,
                false,
                String::new(),
                vec![format!("type machine: broken ({error})")],
                false,
            );
            None
        }
    };
    if let Some(machine) = &type_machine {
        let owned: Vec<issue::Issue> = parsed_issues
            .iter()
            .map(|(_, parsed)| parsed.clone())
            .collect();
        let hierarchy = hierarchy::build(&owned);
        for (path, parsed) in parsed_issues {
            if machine.machine_for(&parsed.r#type).is_err() {
                rows.push(format!(
                    "[TYPE] {}: unknown type '{}' (valid: {})",
                    path.display(),
                    parsed.r#type,
                    machine.valid_types().join(", ")
                ));
            }
            let children = hierarchy.children_of(&parsed.id);
            if let Ok(config) = machine.machine_for(&parsed.r#type) {
                if config.leaf && parsed.parent.is_none() {
                    rows.push(format!(
                        "[HIERARCHY] {}: leaf type '{}' has no parent",
                        path.display(),
                        parsed.r#type
                    ));
                }
                if config.leaf && !children.is_empty() {
                    rows.push(format!(
                        "[HIERARCHY] {}: leaf type '{}' has {} child(ren)",
                        path.display(),
                        parsed.r#type,
                        children.len()
                    ));
                }
                if config.done_when_children_done
                    && !children.is_empty()
                    && children
                        .iter()
                        .all(|child| child.status == IssueStatus::Closed)
                    && parsed.status != IssueStatus::Closed
                {
                    rows.push(format!(
                        "[HIERARCHY] {}: all {} child(ren) closed but status is {} (consider \
                         closing)",
                        path.display(),
                        children.len(),
                        parsed.status
                    ));
                }
            }
            let open_children = children
                .iter()
                .filter(|child| child.status != IssueStatus::Closed)
                .count();
            if parsed.status == IssueStatus::Closed && open_children > 0 {
                rows.push(format!(
                    "[HIERARCHY] {}: closed with {open_children} open child(ren)",
                    path.display()
                ));
            }
        }
    }
    let healthy = rows.is_empty();
    b.push_check(
        "type-hierarchy",
        None,
        healthy,
        "type and hierarchy: ok".to_string(),
        rows,
        false,
    );
}

/// One live file's pairing drift row: `Some(row)` when the file carries
/// both a parseable `stamp_field` frontmatter value and a parseable last
/// `## History` entry and the two disagree. `None` is the skip guard: a
/// file that cannot be judged from its bytes (an unparseable stamp, or
/// no History entry — a fresh create) is never a finding.
fn pairing_drift_row(path: &Path, document: &Document, stamp_field: &str) -> Option<String> {
    let empty = Mapping::new();
    let frontmatter = document.frontmatter.as_ref().unwrap_or(&empty);
    let raw = frontmatter
        .get(Value::String(stamp_field.to_string()))
        .and_then(Value::as_str)?;
    let at = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
    let stamp = at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let logical_body = crate::fold::unfold_managed_tail(&document.body);
    let last_entry = doc::last_history_timestamp(&logical_body)?;
    if stamp == last_entry {
        return None;
    }
    let direction = if stamp > last_entry {
        "postdates"
    } else {
        "predates"
    };
    Some(format!(
        "[PAIRING] {}: {stamp_field} {stamp} {direction} the last History entry {last_entry} \
         (report-only warning; history-enabled doc types and live issues)",
        path.display()
    ))
}

/// The `updated`/History pairing check (cross-cutting, report-only).
///
/// The write path pairs the auto `## History` entry and the frontmatter
/// stamp from one shared value — `updated` on docs, `updated_at` on
/// issues — so on a history-enabled doc or any live issue the last
/// History entry and the stamp must be equal; a mismatch is the
/// managed-pair drift signature (a re-stamp with no entry, or an entry
/// with no re-stamp).
///
/// Scope: docs whose type enables the auto History (the `doc_sections`
/// toggle) and live issue markdown, and only when a parseable last
/// History entry exists — a doc or issue with no entry (a fresh create)
/// cannot be judged from its bytes. Archived records (the compacted
/// JSONL snapshots) are deliberately out of scope: the check is a
/// live-markdown invariant, and the snapshot logs' drift is
/// not a live-file pairing problem. The finding is report-only (a
/// warning class): the pair heals on the next write through the
/// canonical path, not by a repair.
fn updated_history_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    all_docs: &[PathBuf],
    overlay: &issue::TreeOverlay,
) -> Result<(), DoctorError> {
    let doc_sections = vault.doc_sections_config()?;
    let mut rows: Vec<String> = Vec::new();
    for path in all_docs {
        let Ok(text) = fs::read_to_string(overlay.origin(path)) else {
            continue;
        };
        let Ok(document) = Document::parse(&text) else {
            continue;
        };
        let empty = Mapping::new();
        let frontmatter = document.frontmatter.as_ref().unwrap_or(&empty);
        let doc_type = frontmatter
            .get(Value::String("type".to_string()))
            .and_then(Value::as_str)
            .unwrap_or("doc");
        if !doc_sections.enabled(doc_type, crate::doc_sections::Section::History) {
            continue;
        }
        if let Some(row) = pairing_drift_row(path, &document, "updated") {
            rows.push(row);
        }
    }
    // Live issue markdown pairs through the same anchor and the same
    // skip guard. The issue tree is walked directly — never through
    // `all_docs`, which in a `--fix` run also carries issue files after
    // a layout migration. Archived records are JSONL, not markdown: the
    // walk never reaches them.
    let issue_paths = index::markdown_files(vault, &vault.issues_dir())?;
    for path in &issue_paths {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(document) = Document::parse(&text) else {
            continue;
        };
        if let Some(row) = pairing_drift_row(path, &document, "updated_at") {
            rows.push(row);
        }
    }
    let healthy = rows.is_empty();
    b.push_check(
        "updated-history",
        None,
        healthy,
        "updated/History pairing: ok (history-enabled doc types and live issues; \
         archived records are out of scope; report-only warning)"
            .to_string(),
        rows,
        false,
    );
    Ok(())
}

/// Whether a hygiene repair's write lands where the derived index
/// fingerprints: `<docs>/.gitignore` and `<issues>/.gitignore` move their
/// tree aggregate's directory mtime, while `.nask/.gitignore` and the
/// repository-root `.gitignore` sit outside the walk.
fn hygiene_write_is_index_source(vault: &Vault, path: &Path) -> bool {
    path == vault.docs_dir().join(".gitignore") || path == vault.issues_dir().join(".gitignore")
}

/// Record one hygiene repair against the target it writes: the content
/// roots' scoped files move the index's staleness inputs, the rest do not.
fn push_hygiene_repair(vault: &Vault, b: &mut ReportBuilder<'_>, path: &Path, line: String) {
    if hygiene_write_is_index_source(vault, path) {
        b.push_repair(None, line);
    } else {
        b.push_unindexed_repair(None, line);
    }
}

/// The scoped ignore-file hygiene check + reconcile/migrate repairs
/// (cross-cutting). Repairs carry no area: hygiene is not
/// one of the eight `--only` areas.
#[expect(
    clippy::too_many_lines,
    reason = "the scoped-ignore reconcile, migration, and findings pass form one block"
)]
fn hygiene_check(vault: &Vault, b: &mut ReportBuilder<'_>) -> Result<(), DoctorError> {
    if b.fix() && !b.dry_run() {
        match crate::hygiene::write_scoped_ignores(vault) {
            Ok(notes) => {
                for note in &notes {
                    match &note.outcome {
                        crate::hygiene::ScopedWrite::Created => push_hygiene_repair(
                            vault,
                            b,
                            &note.path,
                            format!("gitignore: wrote {}", note.path.display()),
                        ),
                        crate::hygiene::ScopedWrite::Appended => push_hygiene_repair(
                            vault,
                            b,
                            &note.path,
                            format!(
                                "gitignore: appended the nask section to {}",
                                note.path.display()
                            ),
                        ),
                        crate::hygiene::ScopedWrite::Replaced => push_hygiene_repair(
                            vault,
                            b,
                            &note.path,
                            format!(
                                "gitignore: replaced the nask section in {}",
                                note.path.display()
                            ),
                        ),
                        crate::hygiene::ScopedWrite::Unchanged => b.push_info(
                            "gitignore",
                            format!("gitignore: ok ({})", note.path.display()),
                        ),
                        crate::hygiene::ScopedWrite::TreeMissing => b.push_info(
                            "gitignore",
                            format!(
                                "gitignore: skipped {} (tree missing — create it and rerun \
                                 nask vault doctor fix)",
                                note.path.display()
                            ),
                        ),
                        crate::hygiene::ScopedWrite::Unreadable(error) => b.push_check(
                            "gitignore",
                            None,
                            false,
                            String::new(),
                            vec![format!(
                                "gitignore: skipped {} (cannot read: {error}) — no bytes were \
                                 written; fix the file and rerun nask vault doctor fix",
                                note.path.display()
                            )],
                            false,
                        ),
                    }
                }
            }
            Err(error) => {
                b.push_check(
                    "gitignore",
                    None,
                    false,
                    String::new(),
                    vec![format!("gitignore: write failed ({error})")],
                    false,
                );
            }
        }
        match crate::hygiene::migrate_legacy_root_sections(vault) {
            Ok(notes) => {
                for note in &notes {
                    if note.outcome == crate::hygiene::MigrationOutcome::Removed {
                        push_hygiene_repair(
                            vault,
                            b,
                            &vault.root.join(".gitignore"),
                            format!("gitignore: removed legacy root section ({})", note.label),
                        );
                    }
                }
            }
            Err(error) => {
                b.push_check(
                    "gitignore",
                    None,
                    false,
                    String::new(),
                    vec![format!("gitignore: migration failed ({error})")],
                    false,
                );
            }
        }
    }
    if b.fix() && b.dry_run() {
        let findings = crate::hygiene::findings(vault)?;
        for finding in findings.iter().filter(|finding| finding.fixable) {
            push_hygiene_repair(
                vault,
                b,
                &finding.path,
                format!("gitignore: would reconcile {}", finding.path.display()),
            );
        }
    }
    let findings = crate::hygiene::findings(vault)?;
    let rows: Vec<String> = findings
        .iter()
        .map(|finding| format!("[GITIGNORE] {}: {}", finding.path.display(), finding.detail))
        .collect();
    let healthy = rows.is_empty();
    let fixable = findings.iter().all(|finding| finding.fixable);
    // A clean post-fix reconciliation is already stated by the per-file
    // lines above; the original catalogue only prints the summary line
    // on the diagnose path or when findings remain.
    if !healthy || !b.fix() {
        b.push_check(
            "gitignore",
            None,
            healthy,
            "gitignore: ok".to_string(),
            rows,
            fixable,
        );
    }
    Ok(())
}

/// The derived-index check + rebuild repair (area `index`).
///
/// The freshness claim is declined exactly when the run has recorded a
/// repair that writes a source the index fingerprints: freshness is a
/// fingerprint of the on-disk sources, and no read-only projection can
/// compute the fingerprint the post-repair tree will carry. The predicate
/// reads the run's own plan, never one area's projection, so archive
/// compaction, sections backfill, layout scaffolding, a projected move and a
/// register repair that moves the registered-file fingerprint are all
/// treated the same way. The honest row names the rebuild the fix will
/// perform.
fn index_check(vault: &Vault, b: &mut ReportBuilder<'_>) -> Result<(), DoctorError> {
    if !b.fix() {
        if let Some(hint) = reindex::reindex_hint(reindex::freshness(vault)) {
            b.push_check(
                "index",
                Some(DoctorArea::Index),
                false,
                String::new(),
                vec![hint.to_string()],
                true,
            );
        } else {
            let documents = index::Index::open(vault)?.map_or(0, |index| index.doc_count());
            b.push_check(
                "index",
                Some(DoctorArea::Index),
                true,
                format!("index: built ({documents} docs)"),
                Vec::new(),
                false,
            );
        }
        return Ok(());
    }
    if b.dry_run() {
        if b.writes_index_sources() {
            // The planned repairs write a source the index fingerprints, so
            // its staleness inputs move with them. The fix rebuilds after
            // its repairs; the projection cannot see the state the writes
            // will leave, so it declines the freshness claim rather than
            // making one it cannot establish.
            b.push_check(
                "index",
                Some(DoctorArea::Index),
                false,
                String::new(),
                vec![
                    "index: would rebuild after the planned repairs (freshness is read from the \
                     tree they leave, which a dry run cannot fingerprint)"
                        .to_string(),
                ],
                true,
            );
            return Ok(());
        }
        let fresh = reindex::freshness(vault) == reindex::IndexFreshness::Fresh;
        b.push_check(
            "index",
            Some(DoctorArea::Index),
            fresh,
            "index: built".to_string(),
            vec!["index: would rebuild".to_string()],
            true,
        );
        return Ok(());
    }
    // Freshness gate: a repair run ensures the index
    // is BUILT, not endlessly rebuilt — a fresh index (nothing since the
    // last build changed the sources) is left untouched and the run
    // reports the no-op. Missing/stale/unreadable state still rebuilds
    // (the pre-repair content may have moved the fingerprints).
    if reindex::freshness(vault) == reindex::IndexFreshness::Fresh {
        b.push_check(
            "index",
            Some(DoctorArea::Index),
            true,
            "index: ok (fresh)".to_string(),
            Vec::new(),
            false,
        );
        return Ok(());
    }
    match index::build(vault) {
        Ok(report) => {
            if report.skipped.is_empty() {
                b.push_unindexed_repair(Some(DoctorArea::Index), "index: built".to_string());
            } else {
                b.push_unindexed_repair(
                    Some(DoctorArea::Index),
                    format!("index: built ({} file(s) skipped)", report.skipped.len()),
                );
                let rows: Vec<String> = report
                    .skipped
                    .iter()
                    .map(|(path, reason)| format!("index: skipped {} ({reason})", path.display()))
                    .collect();
                b.push_check(
                    "index-skipped",
                    Some(DoctorArea::Index),
                    false,
                    String::new(),
                    rows,
                    false,
                );
            }
        }
        Err(error) => {
            b.push_check(
                "index",
                Some(DoctorArea::Index),
                false,
                String::new(),
                vec![format!("index: build failed ({error})")],
                true,
            );
        }
    }
    Ok(())
}

/// One document's identity as the doctor walk saw it: the file, its
/// frontmatter id, and the type the frontmatter declares (when it declares
/// one). The id is recorded even when it is not a vault address, so the
/// id-format check can name the file that carries a hand-written id.
struct DocIdEntry {
    path: PathBuf,
    id: String,
    declared_type: Option<String>,
    /// Whether this run re-minted the entry's id, or planned to on a dry
    /// run. A dry run writes nothing, so `id` keeps the pre-repair value
    /// there; the later checks read this flag instead of the id.
    id_repaired: bool,
}

/// Whether the entry's declared type is a doc type of this vault: only
/// such a document holds a doc identity, so only it can lose an id
/// address (a foreign file with an `id:` never had one).
fn is_declared_doc(schema: &DocSchema, entry: &DocIdEntry) -> bool {
    entry
        .declared_type
        .as_deref()
        .is_some_and(|declared| schema.doc_types.contains_key(declared))
}

/// Flag a document whose frontmatter id equals an issue id — live or
/// archived — and, on a fix run, re-generate the DOCUMENT's id.
///
/// Generated ids are unique by construction (`ids::existing_ids` reads the
/// identity field of both namespaces), so a collision means the vault was
/// written before that guarantee held. The issue side is the tracker's
/// primary key and never moves; the document is the side that is
/// re-generated. A duplicate between two DOCUMENTS is deliberately not
/// repaired here: both sides are documents, the resolution already refuses
/// the name loudly, and choosing which one loses its id is a product
/// decision, not a repair.
///
/// A repair (or a planned one on a dry run) updates the entry: the id is
/// replaced on a real run and the entry is marked either way, so the checks
/// that run after this one read the current state, never the pre-repair
/// walk.
fn id_collisions_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    doc_ids: &mut [DocIdEntry],
    issues: &[(PathBuf, issue::Issue)],
) {
    let issue_ids: HashSet<&str> = issues.iter().map(|(_, issue)| issue.id.as_str()).collect();
    // Indices plus owned values: the repair mutates the entry, so the loop
    // cannot hold a borrow of the slice.
    let collisions: Vec<(usize, PathBuf, String)> = doc_ids
        .iter()
        .enumerate()
        .filter(|(_, entry)| issue_ids.contains(entry.id.as_str()))
        .map(|(index, entry)| (index, entry.path.clone(), entry.id.clone()))
        .collect();
    if collisions.is_empty() {
        b.push_check(
            "id-collisions",
            None,
            true,
            "id collisions: none".to_string(),
            Vec::new(),
            true,
        );
        return;
    }

    let mut remaining: Vec<String> = Vec::new();
    let mut regenerated = 0usize;
    for (index, path, id) in &collisions {
        let row = format!(
            "[ID-COLLISION] {}: id {id} is also an issue id",
            path.display()
        );
        if !b.fix() {
            remaining.push(row);
            continue;
        }
        if b.dry_run() {
            b.push_repair(
                None,
                format!(
                    "id collision: would re-generate {} (id {id} -> a fresh id)",
                    path.display()
                ),
            );
            doc_ids[*index].id_repaired = true;
            remaining.push(row);
            continue;
        }
        match remint_doc_id(vault, path, id) {
            Ok(fresh) => {
                regenerated += 1;
                doc_ids[*index].id.clone_from(&fresh);
                doc_ids[*index].id_repaired = true;
                b.push_repair(
                    None,
                    format!(
                        "id collision: re-generated {} (id {id} -> {fresh})",
                        path.display()
                    ),
                );
            }
            Err(error) => remaining.push(format!("{row} (re-generation failed: {error})")),
        }
    }
    let healthy = remaining.is_empty();
    let ok_line = if regenerated == 0 {
        "id collisions: none".to_string()
    } else {
        format!("id collisions: none ({regenerated} re-generated)")
    };
    b.push_check("id-collisions", None, healthy, ok_line, remaining, true);
}

/// Flag two LIVE issue files claiming one id. Report-only: re-generating
/// an issue's id means rewriting the cross-references that name it, which
/// is a migration rather than a frontmatter edit — the finding names both
/// files so the repair can be decided.
///
/// The caller passes the LIVE walk only. An archived record and a live
/// file with the same id are the hydrated state — `hydrate` re-materialises
/// a record and keeps it in the archive — which the index already treats as
/// legitimate ("the live file wins"), so reporting it would fail a healthy
/// vault on a documented operation. The distinction is structural here (the
/// slice the caller built), never a path-prefix test: the synthetic
/// `<archive>#<id>` path sits under the issues directory too.
fn issue_id_duplicates_check(b: &mut ReportBuilder<'_>, issues: &[(PathBuf, issue::Issue)]) {
    let mut by_id: std::collections::BTreeMap<&str, Vec<&Path>> = std::collections::BTreeMap::new();
    for (path, issue) in issues {
        by_id
            .entry(issue.id.as_str())
            .or_default()
            .push(path.as_path());
    }
    let rows: Vec<String> = by_id
        .iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, paths)| {
            format!(
                "[ID-DUPLICATE] {id}: claimed by {}",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    let healthy = rows.is_empty();
    b.push_check(
        "issue-id-duplicates",
        None,
        healthy,
        "issue id duplicates: none".to_string(),
        rows,
        false,
    );
}

/// Flag a live issue whose file stem does not address the id it carries:
/// a file renamed by hand, or a frontmatter `id` edited by hand. The
/// resolver reaches an issue through its stem (`<id>` or `<id>-<slug>`),
/// so either state leaves the id — or the address the user believes the
/// issue still holds — unreachable, and nothing reports it beyond a
/// `target not found` on the next lookup.
///
/// Report-only: repairing means moving an address other artefacts may
/// reference (a stem rename or a frontmatter-id rewrite), which is a
/// migration rather than a frontmatter edit. The finding names the file,
/// the id and the stem so that migration can be decided.
fn issue_id_address_check(b: &mut ReportBuilder<'_>, issues: &[(PathBuf, issue::Issue)]) {
    let rows: Vec<String> = issues
        .iter()
        .filter_map(|(path, issue)| {
            let stem = path.file_stem().and_then(|stem| stem.to_str())?;
            (!issue::stem_addresses_id(stem, &issue.id)).then(|| {
                format!(
                    "[ID-ADDRESS] {}: id {} is not addressed by stem {stem}",
                    path.display(),
                    issue.id
                )
            })
        })
        .collect();
    let healthy = rows.is_empty();
    b.push_check(
        "issue-id-address",
        Some(DoctorArea::Slugs),
        healthy,
        "issue id address: ok".to_string(),
        rows,
        false,
    );
}

/// Flag a declared-type document whose frontmatter id is not the vault id
/// shape. Such an id is not an address: the document keeps its kind and
/// its path and stem addresses, and only the id address is withheld — so
/// nothing reports the loss on use unless doctor does. On a fix run the id
/// is re-minted through the same locked, atomic seam the issue-collision
/// repair uses; the declared type, every other field and the body are
/// untouched, and the document gains its id address back.
///
/// An entry an earlier check already repaired is skipped and an entry this
/// check repairs is marked, so one document is never re-minted twice in a
/// run and the duplicate report never reads an id the run removed.
fn doc_id_format_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    schema: Option<&DocSchema>,
    docs: &mut [DocIdEntry],
) {
    // A broken schema is its own loud finding: the declared types cannot
    // be classified, so the id checks stay out of it.
    let Some(schema) = schema else {
        return;
    };
    let findings: Vec<usize> = docs
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            !entry.id_repaired
                && is_declared_doc(schema, entry)
                && !doc::is_valid_id(vault, &entry.id)
        })
        .map(|(index, _)| index)
        .collect();
    if findings.is_empty() {
        b.push_check(
            "doc-id-format",
            None,
            true,
            "doc id format: ok".to_string(),
            Vec::new(),
            true,
        );
        return;
    }

    let mut remaining: Vec<String> = Vec::new();
    let mut regenerated = 0usize;
    for index in findings {
        let path = docs[index].path.clone();
        let id = docs[index].id.clone();
        let row = format!(
            "[ID-FORMAT] {}: id {:?} is not a vault id: expected {}",
            path.display(),
            id,
            doc::id_shape(vault)
        );
        if !b.fix() {
            remaining.push(row);
            continue;
        }
        if b.dry_run() {
            b.push_repair(
                None,
                format!(
                    "id format: would re-generate {} (id {id} -> a fresh id)",
                    path.display()
                ),
            );
            docs[index].id_repaired = true;
            remaining.push(row);
            continue;
        }
        match remint_doc_id(vault, &path, &id) {
            Ok(fresh) => {
                regenerated += 1;
                docs[index].id.clone_from(&fresh);
                docs[index].id_repaired = true;
                b.push_repair(
                    None,
                    format!(
                        "id format: re-generated {} (id {id} -> {fresh})",
                        path.display()
                    ),
                );
            }
            Err(error) => remaining.push(format!("{row} (re-generation failed: {error})")),
        }
    }
    let healthy = remaining.is_empty();
    let ok_line = if regenerated == 0 {
        "doc id format: ok".to_string()
    } else {
        format!("doc id format: ok ({regenerated} re-generated)")
    };
    b.push_check("doc-id-format", None, healthy, ok_line, remaining, true);
}

/// Flag two declared-type documents claiming one id. The id is an address
/// whose resolution is ambiguous, and generated ids never collide — so the
/// state comes from the pre-generator spelling or a hand edit, never from
/// a writer. Report-only: both sides are documents, nothing marks which one
/// should lose its id, and choosing would be a guess. The finding names the
/// id and every claimant.
///
/// Only a contract-shaped id is considered: an id that is not an address
/// cannot be ambiguous, and a shared one is the id-format check's finding
/// (which re-mints both). An entry this run already repaired is skipped —
/// its id is fresh, or (on a dry run) the entry is marked and the stale
/// value must not be read as a live claim.
fn doc_id_duplicates_check(
    vault: &Vault,
    b: &mut ReportBuilder<'_>,
    schema: Option<&DocSchema>,
    docs: &[DocIdEntry],
) {
    let Some(schema) = schema else {
        return;
    };
    let mut by_id: std::collections::BTreeMap<&str, Vec<&Path>> = std::collections::BTreeMap::new();
    for entry in docs {
        if entry.id_repaired
            || !is_declared_doc(schema, entry)
            || !doc::is_valid_id(vault, &entry.id)
        {
            continue;
        }
        by_id
            .entry(entry.id.as_str())
            .or_default()
            .push(&entry.path);
    }
    let rows: Vec<String> = by_id
        .iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, paths)| {
            format!(
                "[ID-DUPLICATE] {id}: claimed by {}",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    let healthy = rows.is_empty();
    b.push_check(
        "doc-id-duplicates",
        None,
        healthy,
        "doc id duplicates: none".to_string(),
        rows,
        false,
    );
}

/// Re-generate one document's frontmatter id through the shared atomic,
/// locked write seam, keeping every other field and the body
/// byte-for-byte. The lock is taken before the read (so the
/// read-modify-write is serialised against a concurrent mutation) and the
/// write is a temp-file rename (so a crash mid-repair cannot truncate the
/// document). The fresh id comes from the same generator every writer
/// uses, so the repair cannot mint a second collision.
fn remint_doc_id(vault: &Vault, path: &Path, old_id: &str) -> Result<String, DoctorError> {
    let _lock = crate::edit_batch::lock_target_path(vault, path)?;
    let text = fs::read_to_string(path)?;
    let fresh = crate::ids::generate_unique_id(
        vault,
        &format!("doctor:id-repair:{old_id}:{}", crate::ids::fresh_salt()),
    )?;
    let updated = parse::set_frontmatter_key(&text, "id", fresh.clone())?;
    crate::edit_batch::write_atomic(path, &updated)?;
    Ok(fresh)
}

/// Check that a file parses as markdown + frontmatter, returning the
/// parsed document so a caller that needs its frontmatter (the id
/// collision check) does not read the file a second time.
fn check_parse(path: &Path) -> Result<Document, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("{}: io error: {error}", path.display()))?;
    Document::parse(&text).map_err(|error| format!("{}: parse error: {error}", path.display()))
}

/// Check an issue file's `status`/`priority` field values.
fn check_issue_values(path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("{}: io error: {error}", path.display()))?;
    let document = Document::parse(&text)
        .map_err(|error| format!("{}: parse error: {error}", path.display()))?;
    let empty = Mapping::new();
    let frontmatter = document.frontmatter.as_ref().unwrap_or(&empty);
    schema::validate_issue_values(frontmatter)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// Whether the register declares a walk path, for the doctor scan's
/// content-root filter.
fn registered_file(vault: &Vault, path: &Path) -> bool {
    crate::target::register_membership(vault, path) == crate::target::RegisterMembership::Registered
}

/// The repair belt: a file-level repair refuses a register entry by name.
/// The walk never enumerates one (a legal key sits outside both content
/// roots), so this guards a direct caller of the repair helpers.
fn refuse_registered_repair(vault: &Vault, path: &Path) -> Result<(), DoctorError> {
    if registered_file(vault, path) {
        return Err(DoctorError::Registered(path.to_path_buf()));
    }
    Ok(())
}

/// Markdown files under the configured docs tree that doctor treats as
/// user docs — the canonical content walk (`index::markdown_files`), which
/// already excludes a `templates` component, so doctor's docs scan and fix
/// scope derive from the same rule every other surface uses.
fn doctor_doc_paths(vault: &Vault) -> Result<Vec<PathBuf>, DoctorError> {
    Ok(index::markdown_files(vault, &vault.docs_dir())?)
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]

    use std::fs;

    use super::*;

    fn scratch_vault(name: &str) -> Vault {
        let dir = crate::test_support::scratch_path(format!(
            "nask-doctor-unit-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Vault::init(&dir, "TEST").unwrap()
    }

    fn same_file_case_finding() -> ManagedPathFinding {
        ManagedPathFinding {
            key: "readme.md".to_string(),
            declared_type: "raw".to_string(),
            rule: "MANAGED-CASE",
            warn: true,
            message: "the names are one file here".to_string(),
            repair: ManagedPathRepair::Rekey {
                on_disk_key: "README.md".to_string(),
            },
        }
    }

    fn run_managed_and_index(
        vault: &Vault,
        dry_run: bool,
        findings: &[ManagedPathFinding],
    ) -> DoctorRun {
        let options = DoctorOptions {
            paths: &[],
            only: &[DoctorArea::Managed, DoctorArea::Index],
            fix: true,
            dry_run,
            skeleton_only: false,
            annotations: &[],
        };
        let mut b = ReportBuilder::new(&options, false);
        managed_check_with(vault, &mut b, findings);
        index_check(vault, &mut b).unwrap();
        b.finish()
    }

    fn run_managed_area(
        vault: &Vault,
        dry_run: bool,
        findings: &[ManagedPathFinding],
    ) -> DoctorRun {
        let options = DoctorOptions {
            paths: &[],
            only: &[DoctorArea::Managed],
            fix: true,
            dry_run,
            skeleton_only: false,
            annotations: &[],
        };
        let mut b = ReportBuilder::new(&options, false);
        managed_check_with(vault, &mut b, findings);
        b.finish()
    }

    fn managed_repair_lines(run: &DoctorRun) -> Vec<String> {
        run.events
            .iter()
            .filter(|event| {
                event.area == Some(DoctorArea::Managed) && event.kind == DoctorEventKind::Repair
            })
            .flat_map(|event| event.lines.clone())
            .collect()
    }

    fn gitignored_finding_for(key: &str) -> ManagedPathFinding {
        ManagedPathFinding {
            key: key.to_string(),
            declared_type: "raw".to_string(),
            rule: "MANAGED-GITIGNORED",
            warn: true,
            message: "the path is gitignored (an ignore rule)".to_string(),
            repair: ManagedPathRepair::RemoveEntry,
        }
    }

    #[test]
    fn a_same_file_case_rekey_then_gitignored_removal_reaches_the_removed_entry() {
        let vault = scratch_vault("case-rekey-gitignored");
        fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        if !config.ends_with('\n') {
            config.push('\n');
        }
        config.push_str("managed_paths:\n  readme.md: raw\n");
        fs::write(&config_path, config).unwrap();
        let before_file = fs::read(vault.root.join("README.md")).unwrap();
        let before_config = fs::read_to_string(&config_path).unwrap();
        let findings = [
            same_file_case_finding(),
            gitignored_finding_for("readme.md"),
        ];

        let planned = run_managed_area(&vault, true, &findings);
        assert!(planned.healthy, "{:?}", planned.events);
        assert_eq!(
            managed_repair_lines(&planned),
            vec![
                "managed: would rewrite key readme.md -> README.md (declared type raw)".to_string(),
                "managed: would remove README.md (gitignored path)".to_string(),
            ]
        );
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            before_config,
            "a dry run writes no config"
        );

        let fixed = run_managed_area(&vault, false, &findings);
        assert!(fixed.healthy, "{:?}", fixed.events);
        assert_eq!(
            planned.healthy, fixed.healthy,
            "dry-run and fix agree on the combined repair"
        );
        assert_eq!(
            managed_repair_lines(&fixed),
            vec![
                "managed: rewrote key readme.md -> README.md (declared type raw)".to_string(),
                "managed: removed README.md (gitignored path)".to_string(),
            ]
        );
        let after = fs::read_to_string(&config_path).unwrap();
        let register = crate::config::managed_paths_register(&after);
        assert!(
            register.is_empty(),
            "the entry is gone after the rekey and removal: {after}"
        );
        assert_eq!(
            fs::read(vault.root.join("README.md")).unwrap(),
            before_file,
            "the registered file stays byte-identical"
        );
    }

    #[test]
    fn a_removal_that_makes_no_change_is_reported_as_a_residual() {
        let vault = scratch_vault("removal-no-change");
        let findings = [ManagedPathFinding {
            key: "ghost.md".to_string(),
            declared_type: "raw".to_string(),
            rule: "MANAGED-STALE",
            warn: false,
            message: "registered document is missing".to_string(),
            repair: ManagedPathRepair::RemoveEntry,
        }];
        let fixed = run_managed_area(&vault, false, &findings);
        assert!(!fixed.healthy, "{:?}", fixed.events);
        assert!(
            managed_repair_lines(&fixed).is_empty(),
            "no applied repair row is reported when the register did not change: {:?}",
            fixed.events
        );
        let check = fixed
            .events
            .iter()
            .find(|event| {
                event.id == "managed" && matches!(event.kind, DoctorEventKind::Check { .. })
            })
            .expect("the managed check is reported");
        assert!(
            check
                .lines
                .iter()
                .any(|row| row.contains("MANAGED-STALE") && row.contains("no change")),
            "the residual row states that nothing changed: {:?}",
            check.lines
        );
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one injected same-file case scenario: plan, apply, verify and re-diagnose"
    )]
    #[test]
    fn the_same_file_case_repair_rekeys_through_the_injected_finding() {
        let vault = scratch_vault("case-rekey");
        fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        if !config.ends_with('\n') {
            config.push('\n');
        }
        config.push_str("managed_paths:\n  readme.md: raw\n");
        fs::write(&config_path, config).unwrap();
        crate::index::build(&vault).unwrap();
        assert_eq!(reindex::freshness(&vault), reindex::IndexFreshness::Fresh);
        let before_config = fs::read_to_string(&config_path).unwrap();
        let before_file = fs::read(vault.root.join("README.md")).unwrap();

        let planned = run_managed_and_index(&vault, true, &[same_file_case_finding()]);
        assert!(planned.healthy, "{:?}", planned.events);
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            before_config,
            "a dry run writes no config"
        );
        assert_eq!(
            fs::read(vault.root.join("README.md")).unwrap(),
            before_file,
            "the registered file is untouched"
        );
        let managed_repair = planned
            .events
            .iter()
            .find(|event| {
                event.area == Some(DoctorArea::Managed) && event.kind == DoctorEventKind::Repair
            })
            .expect("the dry run plans the rekey");
        assert_eq!(
            managed_repair.lines,
            vec![
                "managed: would rewrite key readme.md -> README.md (declared type raw)".to_string()
            ]
        );
        let index_check = planned
            .events
            .iter()
            .find(|event| event.id == "index")
            .expect("the index check runs");
        assert!(
            matches!(
                index_check.kind,
                DoctorEventKind::Check {
                    healthy: false,
                    fixable: true
                }
            ),
            "a rekey moves the registered-file fingerprint: {index_check:?}"
        );
        assert!(
            index_check
                .lines
                .iter()
                .any(|row| row.contains("would rebuild after the planned repairs")),
            "{:?}",
            index_check.lines
        );

        let fixed = run_managed_and_index(&vault, false, &[same_file_case_finding()]);
        assert!(fixed.healthy, "{:?}", fixed.events);
        assert_eq!(planned.healthy, fixed.healthy);
        let managed_repair = fixed
            .events
            .iter()
            .find(|event| {
                event.area == Some(DoctorArea::Managed) && event.kind == DoctorEventKind::Repair
            })
            .expect("the fix reports the rekey");
        assert_eq!(
            managed_repair.lines,
            vec!["managed: rewrote key readme.md -> README.md (declared type raw)".to_string()]
        );
        let after_config = fs::read_to_string(&config_path).unwrap();
        let register = crate::config::managed_paths_register(&after_config);
        assert!(
            register.get("README.md").is_some(),
            "the key is rewritten to the on-disk spelling: {after_config}"
        );
        assert!(register.get("readme.md").is_none(), "{after_config}");
        assert_eq!(
            fs::read(vault.root.join("README.md")).unwrap(),
            before_file,
            "the registered file stays byte-identical"
        );
        assert!(
            fixed.events.iter().any(|event| {
                event.area == Some(DoctorArea::Index)
                    && event.kind == DoctorEventKind::Repair
                    && event
                        .lines
                        .iter()
                        .any(|row| row.starts_with("index: built"))
            }),
            "the fix rebuilds the index the dry run named: {:?}",
            fixed.events
        );
        assert_eq!(reindex::freshness(&vault), reindex::IndexFreshness::Fresh);

        // A second production diagnose sees a clean register.
        let options = DoctorOptions {
            paths: &[],
            only: &[],
            fix: false,
            dry_run: false,
            skeleton_only: false,
            annotations: &[],
        };
        let diagnose = doctor_run(&vault, &options).unwrap();
        let managed = diagnose
            .events
            .iter()
            .find(|event| event.id == "managed")
            .expect("the managed check runs");
        assert_eq!(managed.lines, vec!["managed: ok".to_string()]);
        assert!(matches!(
            managed.kind,
            DoctorEventKind::Check { healthy: true, .. }
        ));
    }

    #[test]
    fn doc_refusal_detail_keeps_noun_phrase_errors_verbatim() {
        let invalid_category = doc::DocError::InvalidCategory("../outside".to_string());
        assert_eq!(
            doc_refusal_detail(&invalid_category, "the destination directory"),
            "invalid category: ../outside",
            "a noun-phrase error is never handed a subject prefix"
        );
        let config = doc::DocError::Config(
            "the docs root `docs` resolves outside the vault root".to_string(),
        );
        assert_eq!(
            doc_refusal_detail(&config, "the destination directory"),
            "config error: the docs root `docs` resolves outside the vault root"
        );
        let precondition =
            doc::DocError::Precondition(crate::mutation::PreconditionError::required("docs/x.md"));
        assert_eq!(
            doc_refusal_detail(&precondition, "the document"),
            precondition.to_string()
        );
    }

    #[test]
    fn doc_refusal_detail_keeps_predicate_clauses_reading_about_their_subject() {
        let claimed = doc::DocError::EntryPath {
            path: "docs/adr/ADR-0010-claim.md".to_string(),
            reason: "destination docs/adr/ADR-0010-claim.md claims ADR number ADR-0010, \
                     which docs/adr/ADR-0010-holder.md already holds: give this document a \
                     number no other document claims, then rename it again"
                .to_string(),
        };
        assert_eq!(
            doc_refusal_detail(&claimed, "the document"),
            "the document claims ADR number ADR-0010, which docs/adr/ADR-0010-holder.md \
             already holds: give this document a number no other document claims"
        );
        let unmarked = doc::DocError::EntryPath {
            path: "docs/adr/plain-adr.md".to_string(),
            reason: "destination docs/adr/plain-adr.md carries no ADR number in its file \
                     name: name it ADR-NNNN-<slug>.md so the explicit destination carries a \
                     number"
                .to_string(),
        };
        assert_eq!(
            doc_refusal_detail(&unmarked, "the document"),
            "the document carries no ADR number in its file name: name it \
             ADR-NNNN-<slug>.md so the file name carries a number"
        );
        let symlinked = doc::DocError::EntryPath {
            path: "docs".to_string(),
            reason: "destination docs has a symlinked component below the docs root \
                     (sub): every directory between the file and the root must be real"
                .to_string(),
        };
        assert_eq!(
            doc_refusal_detail(&symlinked, "the destination directory"),
            "the destination directory has a symlinked component below the docs root (sub): \
             every directory between the file and the root must be real"
        );
    }
}
