// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Fix-based markdown formatting (`nask vault fmt`): the rumdl fix
//! engine (through [`crate::lint`]) behind a per-file safety pipeline.
//!
//! # Per-file pipeline
//!
//! Per-target lock (`.nask/locks/`) → read → classify the target and
//! parse the source → fix pass on LF-normalized text (line-ending
//! convention restored; the rumdl rules plus the nask-native
//! normalisations the target's scope selects) → validation gates →
//! compare-and-swap atomic write of the fixed bytes. The document is
//! never re-serialized: bytes the fix pass did not touch stay
//! byte-identical.
//!
//! # Validation gates (before any byte is written)
//!
//! 1. The fixed output parses; docs and issues additionally pass the
//!    effective-schema delta check (pre-existing violations are
//!    tolerated, introduced ones are refused).
//! 2. The fix pass introduces no new markdown-rule findings, no new
//!    nask-native findings, and no managed-tail damage versus the
//!    pre-fix baseline. On a managed target the fix pass masks the
//!    `## Comments` span before the engine runs and splices the original
//!    span bytes back verbatim, so the thread stays opaque to every fix
//!    while fixes outside the span still land.
//! 3. Every protected range ([`crate::target::protected_ranges_for`]) is
//!    byte-identical between the pre- and post-fix texts — a file whose
//!    managed ranges would change is refused, never written.
//! 4. Plain markdown keeps exactly one trailing newline: the fix
//!    pass's EOF normalisation repairs a non-canonical shape, and the
//!    gate refuses any pass output that still violates it.
//! 5. A non-converged fix pass or a lost comments span is fatal for the
//!    file.
//!
//! # Freshness
//!
//! `fmt` is a bulk mutation: it takes no caller version token. The
//! per-file compare-and-swap write under the per-target lock is the
//! concurrency control, and a write that races an external edit is
//! reported as a per-file conflict. `check` mode (the `--check` and
//! `--dry-run` spellings) is the preview: it computes and reports
//! without writing.
//!
//! # Scope
//!
//! The default walk is vault-wide (docs + issues) through the rumdl
//! discovery walk, so `.gitignore`/`.ignore` handling follows the vault
//! `.rumdl.toml` `respect-gitignore` setting, and hidden entries
//! (`.trash/`, `.archive/`, any dot-entry) are never content. The
//! `.rumdl.toml` `exclude` globs skip matched files unless `no_exclude`
//! is set. Explicit paths resolve exactly like `vault lint`:
//! vault-contained, a directory recurses, explicit files are accepted.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::edit_batch;
use crate::edit_ops::SpanOwnership;
use crate::issue;
use crate::lint::{self, FixPass, LintInput, UnknownRule};
use crate::parse::Document;
use crate::target::{self, Target, TargetKind};
use crate::vault::Vault;

/// Options for one fmt run.
#[derive(Debug, Clone, Default)]
pub struct FmtOptions {
    /// Compute the fixes without writing (`--check` / `--dry-run`).
    pub check: bool,
    /// Restrict the fix pass to these markdown rule ids (canonical or
    /// alias form; empty means every active rule may fix). The pass's
    /// native normalisations (the TABLE-SEPARATOR clamp, the
    /// plain-markdown EOF shape) also ride the unrestricted pass only:
    /// a restricted pass changes nothing beyond the allowlist.
    pub rules: Vec<String>,
    /// Ignore the vault `.rumdl.toml` `exclude` globs.
    pub no_exclude: bool,
    /// Retain the pre- and post-fix text of every changed file (the
    /// `--diff` rendering input).
    pub keep_text: bool,
}

/// One processed file in a fmt report.
#[derive(Debug, Clone)]
pub struct FmtFile {
    /// The vault-relative display path.
    pub path: String,
    /// Whether the fix pass changed the file's bytes.
    pub changed: bool,
    /// The rules that applied a fix, sorted.
    pub fixed_rules: Vec<String>,
    /// Iterations the fix loop ran.
    pub iterations: usize,
    /// Whether the fix loop converged.
    pub converged: bool,
    /// Whether the fixed bytes were written (always `false` in check mode).
    pub wrote: bool,
    /// The post-write version token, when the file was written.
    pub version: Option<String>,
    /// The pre-fix text, when [`FmtOptions::keep_text`] is set and the
    /// file changed.
    pub before: Option<String>,
    /// The post-fix text, when [`FmtOptions::keep_text`] is set and the
    /// file changed.
    pub after: Option<String>,
}

/// One refused file: the fix pass produced a result the safety gates
/// reject, so the file was left untouched.
#[derive(Debug, Clone)]
pub struct FmtConflict {
    /// The vault-relative display path.
    pub path: String,
    /// Why the file was refused.
    pub reason: String,
}

/// The report of one fmt run.
#[derive(Debug, Clone, Default)]
pub struct FmtReport {
    /// Every target visited (processed plus refused files).
    pub checked: usize,
    /// Files the fix pass would change (or changed).
    pub changed: usize,
    /// Files the fix pass left byte-identical.
    pub unchanged: usize,
    /// Files whose fixed bytes were written.
    pub written: usize,
    /// Refused files, in target order.
    pub conflicts: Vec<FmtConflict>,
    /// Processed files, in target order.
    pub files: Vec<FmtFile>,
}

/// Errors from fmt orchestration: the failures that abort a whole run
/// (target resolution, the vault-wide context, configuration). Per-file
/// failures are reported as [`FmtConflict`]s, never errors.
#[derive(Debug, Error)]
pub enum FmtError {
    /// Target resolution or the vault-wide lint context failed.
    #[error(transparent)]
    Lint(#[from] lint::LintError),
    /// The doc/issue schema could not be loaded.
    #[error(transparent)]
    Schema(#[from] crate::doc::DocError),
    /// A markdown walk failed.
    #[error(transparent)]
    Walk(#[from] crate::index::IndexError),
    /// A vault configuration block could not be loaded.
    #[error(transparent)]
    Config(#[from] crate::vault::VaultError),
    /// A requested fix-rule id names no active markdown rule.
    #[error(transparent)]
    Rule(#[from] UnknownRule),
}

/// The fix engine seam: apply one fix pass to a document under the
/// target's span ownership. Production runs bind
/// [`lint::fix_markdown_scoped`] to the vault's rule set and fix
/// configuration; the engine's tests substitute deterministic passes so
/// the safety gates are exercised without adversarial rule
/// interactions.
type Fixer<'a> = dyn Fn(&str, &Path, lint::NativeFixScope, SpanOwnership) -> Result<FixPass, lint::LintError>
    + 'a;

/// Format the vault (or the given paths): fix every file the fix engine
/// changes, or report what would change in check mode.
///
/// # Errors
///
/// [`FmtError`] for run-level failures: an unresolvable target, an
/// unparseable vault `.rumdl.toml`, an unknown `--rules` id, or a
/// context/walk failure. Per-file failures are conflicts in the report.
pub fn format_vault(
    vault: &Vault,
    paths: &[PathBuf],
    options: &FmtOptions,
) -> Result<FmtReport, FmtError> {
    let rules = lint::vault_markdown_rules(vault);
    let fixable = lint::resolve_fix_rules(&rules, &options.rules)?;
    let config = lint::vault_fix_config(vault, &fixable)?;
    let targets = resolve_targets(vault, paths, options, &config)?;
    let schema = crate::doc::load_schema(vault)?;
    let (graph, machine, layout, issues, trashed, links) = lint::lint_context(vault)?;
    let input = LintInput {
        vault,
        placement: crate::config::PlacementTable::load(vault),
        register: crate::target::RegisterSnapshot::load(vault),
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
    let fixer = |text: &str, path: &Path, native: lint::NativeFixScope, span: SpanOwnership| {
        lint::fix_markdown_scoped(text, &rules, &config, Some(path), native, span)
    };

    let mut report = FmtReport::default();
    for path in &targets {
        match format_file(vault, &input, path, options, &fixer) {
            Ok(file) => {
                report.changed += usize::from(file.changed);
                report.unchanged += usize::from(!file.changed);
                report.written += usize::from(file.wrote);
                report.files.push(file);
            }
            Err(conflict) => report.conflicts.push(conflict),
        }
    }
    report.checked = report.files.len() + report.conflicts.len();
    Ok(report)
}

/// The targets of one run: explicit paths resolve exactly like
/// `vault lint`; an empty list walks the vault's docs and issues trees
/// through the rumdl discovery walk. The vault `.rumdl.toml` `exclude`
/// globs drop matched files unless [`FmtOptions::no_exclude`] is set.
fn resolve_targets(
    vault: &Vault,
    paths: &[PathBuf],
    options: &FmtOptions,
    config: &rumdl_lib::config::Config,
) -> Result<Vec<PathBuf>, FmtError> {
    let mut targets = if paths.is_empty() {
        let mut walked = default_walk(vault, config);
        // The register is named, not walked: a managed file is formatted
        // only when the caller passes it explicitly. A legal register key
        // sits outside both content roots, so the retain states the
        // walk's contract rather than leaving it incidental.
        walked.retain(|path| {
            !matches!(
                crate::target::register_membership(vault, path),
                crate::target::RegisterMembership::Registered
            )
        });
        walked
    } else {
        lint::resolve_targets(vault, paths)?
    };
    if !options.no_exclude {
        let matchers = lint::vault_exclude_matchers(vault);
        targets.retain(|path| !lint::path_is_excluded(&matchers, vault, path));
    }
    targets.sort();
    targets.dedup();
    Ok(targets)
}

/// The vault-wide default walk over the docs and issues trees: the
/// rumdl discovery walk (markdown selection, `.gitignore`/`.ignore`
/// handling per the vault's `respect-gitignore` setting, vendor-dir
/// pruning off — the rumdl CLI's own walk options). Hidden entries are
/// filtered back out afterwards: the rumdl walk includes them, while
/// nask's content-walk contract is that a hidden entry is never
/// content.
fn default_walk(vault: &Vault, config: &rumdl_lib::config::Config) -> Vec<PathBuf> {
    let walk_options = rumdl_lib::discovery::MarkdownWalkOptions {
        respect_gitignore: config.global.respect_gitignore,
        skip_vendor_dirs: false,
    };
    let excludes = rumdl_lib::discovery::ExcludeMatchers::new(&[]);
    let scan = rumdl_lib::discovery::MarkdownWorkspaceScan::new(&walk_options, &[], &excludes);
    let mut files = Vec::new();
    for root in [vault.docs_dir(), vault.issues_dir()] {
        // A missing tree is a legitimate vault state (the skeleton is
        // created by init and a partial one repaired by the doctor), and
        // the rumdl walk logs a scan warning for a root it cannot read:
        // skip a missing root quietly.
        if !root.is_dir() {
            continue;
        }
        files.extend(scan.collect(&[root]));
    }
    files.retain(|path| !has_hidden_component(&vault.root, path));
    files
}

/// Whether any path component below `root` begins with `.`.
fn has_hidden_component(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative.components().any(|component| {
            matches!(
                component,
                std::path::Component::Normal(name)
                    if name.to_string_lossy().starts_with('.')
            )
        })
    })
}

/// The native-fix scope of one target, from the target's kind, the
/// vault conformance rules, and the pass's rule allowlist: the
/// TABLE-SEPARATOR clamp when its rule is enabled, the canonical EOF
/// shape for plain markdown, and neither under a rule-restricted pass —
/// the allowlist restricts the whole fix dispatch, native normalisations
/// included.
fn native_scope(
    input: &LintInput<'_>,
    options: &FmtOptions,
    target: &Target,
) -> lint::NativeFixScope {
    let unrestricted = options.rules.is_empty();
    lint::NativeFixScope {
        table_separator: unrestricted
            && input
                .conformance
                .table_separator
                .as_lint_severity()
                .is_some(),
        eof: unrestricted && target.kind() == TargetKind::PlainMarkdown,
    }
}

/// Format one file: the per-file critical section. The target is locked
/// for the whole read → fix → validate → write cycle, and the write is a
/// compare-and-swap against the bytes that were read, so a concurrent
/// edit is reported as a conflict instead of being overwritten.
///
/// The lock key follows the target kind, exactly as the entity writers
/// choose it ([`edit_batch::lock_target`]): `issue:<id>` for live issues
/// (the key the issue writers, deleters, and archive movers hold) and
/// `path:<abs>` for docs and plain markdown (the key the doc writers
/// hold). A removal that wins the lock is therefore seen — the under-lock
/// read finds the file gone and the file is refused — instead of being
/// silently undone by fmt's write. A lockless removal (a bare `rm`) is
/// outside the lock discipline; the compare-and-swap write still refuses
/// it whenever the removal lands before the write's own read.
fn format_file(
    vault: &Vault,
    input: &LintInput<'_>,
    path: &Path,
    options: &FmtOptions,
    fixer: &Fixer<'_>,
) -> Result<FmtFile, FmtConflict> {
    let display = lint::display_path(vault, path);
    let conflict = |reason: String| FmtConflict {
        path: display.clone(),
        reason,
    };

    // The lock key needs the target kind, which needs the source: read
    // once to classify, lock the entity, then re-read under the lock as
    // the authoritative baseline.
    let prelock_text = std::fs::read_to_string(path)
        .map_err(|error| conflict(format!("cannot read the file: {error}")))?;
    let prelock_target = classify_target(vault, path, &prelock_text).map_err(&conflict)?;
    let _lock = edit_batch::lock_target(vault, &prelock_target)
        .map_err(|error| conflict(format!("cannot lock the file: {error}")))?;
    let before = std::fs::read_to_string(path)
        .map_err(|error| conflict(format!("cannot read the file: {error}")))?;
    let target = classify_target(vault, path, &before).map_err(&conflict)?;
    if target.kind() != prelock_target.kind() || target.identifier() != prelock_target.identifier()
    {
        return Err(conflict(
            "the target changed while fmt waited for its lock".to_string(),
        ));
    }

    let native = native_scope(input, options, &target);
    let span = SpanOwnership::for_context(target.protection_context(vault));
    let pass = fixer(&before, path, native, span)
        .map_err(|error| conflict(format!("the fix pass failed: {error}")))?;
    if !pass.converged {
        return Err(conflict(non_convergence_reason(&pass)));
    }
    if !pass.changed {
        return Ok(FmtFile {
            path: display,
            changed: false,
            fixed_rules: pass.fixed_rules,
            iterations: pass.iterations,
            converged: pass.converged,
            wrote: false,
            version: None,
            before: None,
            after: None,
        });
    }

    validate_output(vault, input, path, &target, &before, &pass.text).map_err(&conflict)?;

    let mut file = FmtFile {
        path: display.clone(),
        changed: true,
        fixed_rules: pass.fixed_rules,
        iterations: pass.iterations,
        converged: pass.converged,
        wrote: false,
        version: None,
        before: options.keep_text.then(|| before.clone()),
        after: options.keep_text.then(|| pass.text.clone()),
    };
    if options.check {
        return Ok(file);
    }

    edit_batch::write_atomic_checked(path, &before, &pass.text).map_err(|error| {
        conflict(match error {
            edit_batch::AtomicWriteError::Stale { .. } => {
                "the file changed on disk during the run".to_string()
            }
            edit_batch::AtomicWriteError::Io(error) => format!("cannot write the file: {error}"),
        })
    })?;
    file.wrote = true;
    file.version = Some(edit_batch::version_for(&pass.text));
    Ok(file)
}

/// The validation gates between a changed fix pass and any write (see
/// the module doc). Every gate is a refusal, never a repair.
fn validate_output(
    vault: &Vault,
    input: &LintInput<'_>,
    path: &Path,
    target: &Target,
    before: &str,
    after: &str,
) -> Result<(), String> {
    // 1. The fixed output parses, and docs/issues stay schema-valid
    //    under the same delta rule the edit seam applies. A registered
    //    target's output additionally carries no frontmatter block at
    //    byte 0 — the register invariant every write path enforces.
    parse_output(vault, target, after)?;
    edit_batch::refuse_register_frontmatter(target.protection_context(vault), after)?;
    edit_batch::validate_effective_schema(vault, target, before, after)
        .map_err(|error| format!("schema validation failed: {error}"))?;

    // 2. No new findings versus the pre-fix baseline: the shared
    //    markdown delta gate (rumdl findings + managed-tail damage)...
    edit_batch::lint_output_with_rules(
        before,
        after,
        input.rules,
        crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
    )
    .map_err(|error| format!("the fix pass is not clean: {error}"))?;
    // ...extended to the nask-native findings.
    let baseline = lint::native_findings(input, path, before);
    let current = lint::native_findings(input, path, after);
    let introduced = edit_batch::new_lint_findings(&baseline, &current);
    if !introduced.is_empty() {
        return Err(format!(
            "the fix pass would introduce new native findings: {}",
            summarize_findings(&introduced)
        ));
    }

    // 3. Every protected range is byte-identical across the pass.
    if !managed_ranges_preserved(vault, target, before, after)? {
        return Err(
            "the fix pass would change a managed range (protected ranges must stay \
             byte-identical)"
                .to_string(),
        );
    }

    // 4. Plain markdown keeps exactly one trailing newline: the
    //    write-shape invariant of the safety model. The fix pass's EOF
    //    normalisation establishes it (the repair that replaced the
    //    former refusal of non-canonical shapes); this gate is the
    //    invariant check at the write boundary, so any pass that
    //    bypasses the normalisation — a substituted test seam, or a
    //    rule-restricted pass whose shape repair is out of dispatch —
    //    is refused, never written.
    if target.kind() == TargetKind::PlainMarkdown && !has_single_trailing_newline(after) {
        return Err("plain markdown must keep exactly one trailing newline".to_string());
    }
    Ok(())
}

/// Parse the fixed output as the target kind requires: an issue must
/// parse as an issue, a doc or plain markdown as a document.
fn parse_output(vault: &Vault, target: &Target, text: &str) -> Result<(), String> {
    match target.kind() {
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => issue::parse_issue(
            &crate::graph::vault_relative_path(vault, target.path()),
            text,
        )
        .map(|_| ())
        .map_err(|error| format!("the fixed output does not parse as an issue: {error}")),
        TargetKind::ImportedDoc | TargetKind::PlainMarkdown => Document::parse(text)
            .map(|_| ())
            .map_err(|error| format!("the fixed output does not parse: {error}")),
    }
}

/// Whether every protected range of the pre-fix text is byte-identical
/// in the post-fix text. Ranges are recomputed per text (the fixes may
/// shift offsets) and compared in order: same kinds, same bytes.
fn managed_ranges_preserved(
    vault: &Vault,
    target: &Target,
    before: &str,
    after: &str,
) -> Result<bool, String> {
    let before_ranges = target::protected_ranges_for(vault, target, before)
        .map_err(|error| format!("protected ranges: {error}"))?;
    let after_ranges = target::protected_ranges_for(vault, target, after)
        .map_err(|error| format!("protected ranges: {error}"))?;
    if before_ranges.len() != after_ranges.len() {
        return Ok(false);
    }
    Ok(before_ranges.iter().zip(&after_ranges).all(|(pre, post)| {
        pre.kind == post.kind && before.get(pre.start..pre.end) == after.get(post.start..post.end)
    }))
}

/// Whether `text` ends with exactly one newline.
fn has_single_trailing_newline(text: &str) -> bool {
    text.ends_with('\n') && !text.ends_with("\n\n")
}

/// One line naming the introduced findings.
fn summarize_findings(findings: &[lint::Finding]) -> String {
    findings
        .iter()
        .map(|finding| {
            format!(
                "{} at line {}: {}",
                finding.rule, finding.line, finding.message
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The refusal reason for a non-converged fix pass: the conflict cycle
/// when the engine named one, the bare statement otherwise.
fn non_convergence_reason(pass: &FixPass) -> String {
    if pass.conflict_cycle.is_empty() {
        "the fix pass did not converge".to_string()
    } else {
        format!(
            "the fix pass did not converge (conflict cycle: {})",
            pass.conflict_cycle.join(" -> ")
        )
    }
}

/// Classify one markdown path with the resolver's own classifier: an
/// issues-tree file that parses is a live issue; every other path is
/// whatever [`crate::target::target_from_markdown_path`] says — a
/// declared-type document with a frontmatter id is an imported doc, a
/// register entry is a doc without one, and everything else is plain
/// markdown. A file that does not parse under its tree's contract is
/// refused, so the formatter never rewrites unparseable content.
///
/// The resolver is the ONE authority. Classifying on a frontmatter id
/// here made fmt disagree with every read and write surface for a file
/// whose id carries no declared type, and would have made it disagree
/// for a register entry — two classifiers for one path.
fn classify_target(vault: &Vault, path: &Path, text: &str) -> Result<Target, String> {
    if path.starts_with(vault.issues_dir()) {
        let parsed = issue::parse_issue(&crate::graph::vault_relative_path(vault, path), text)
            .map_err(|error| format!("the issue does not parse: {error}"))?;
        return Ok(Target::LiveIssue {
            path: path.to_path_buf(),
            id: parsed.id,
        });
    }
    Document::parse(text).map_err(|error| format!("the document does not parse: {error}"))?;
    crate::target::target_from_markdown_path(vault, path)
        .map_err(|error| format!("the path could not be classified: {error}"))
}

/// Render a unified diff of one changed file for the human review mode.
/// `path` is the display path; the header uses `a/` and `b/` prefixes so
/// the output applies with `git apply`/`patch -p1`.
#[must_use]
pub fn unified_diff(path: &str, before: &str, after: &str) -> String {
    let diff = similar::TextDiff::from_lines(before, after);
    let mut unified = diff.unified_diff();
    unified.header(&format!("a/{path}"), &format!("b/{path}"));
    unified.to_string()
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]

    use super::*;

    fn scratch_vault(name: &str) -> Vault {
        let dir = crate::test_support::scratch_path(format!(
            "nask-fmt-seam-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join("issues")).unwrap();
        Vault::init(&dir, "TEST").expect("init")
    }

    /// Run the per-file pipeline over the file at `path` in `vault` with a
    /// substituted fix pass.
    fn format_path(vault: &Vault, path: &Path, fixer: &Fixer<'_>) -> Result<FmtFile, FmtConflict> {
        let schema = crate::doc::load_schema(vault).unwrap();
        let rules = lint::vault_markdown_rules(vault);
        let (graph, machine, layout, issues, trashed, links) = lint::lint_context(vault).unwrap();
        let input = LintInput {
            vault,
            placement: crate::config::PlacementTable::load(vault),
            register: crate::target::RegisterSnapshot::load(vault),
            schema: &schema,
            conformance: &vault.conformance_config(),
            doc_sections: &vault.doc_sections_config().unwrap(),
            rules: &rules,
            graph: &graph,
            machine: machine.as_ref(),
            layout: &layout,
            issues: &issues,
            trashed: &trashed,
            links: &links,
            blocks_mode: vault.lint_blocks_mode().unwrap(),
        };
        format_file(vault, &input, path, &FmtOptions::default(), fixer)
    }

    /// Run the per-file pipeline over one scratch doc with a substituted
    /// fix pass.
    fn format_with(
        name: &str,
        text: &str,
        fixer: &Fixer<'_>,
    ) -> (std::path::PathBuf, Result<FmtFile, FmtConflict>) {
        let vault = scratch_vault(name);
        let path = vault.docs_dir().join("page.md");
        std::fs::write(&path, text).unwrap();
        let result = format_path(&vault, &path, fixer);
        (path, result)
    }

    fn pass(text: &str) -> FixPass {
        FixPass {
            text: text.to_string(),
            changed: true,
            fixed_rules: vec!["MD032".to_string()],
            iterations: 1,
            converged: true,
            conflicting_rules: Vec::new(),
            conflict_cycle: Vec::new(),
        }
    }

    #[test]
    fn a_non_converged_pass_is_fatal_for_the_file() {
        let text = "# Title\n\nSome text\n- item\n";
        let substituted = "# Title\n\nSome text\n\n- item\n";
        let fixer =
            |_text: &str, _path: &Path, _native: lint::NativeFixScope, _span: SpanOwnership| {
                Ok(FixPass {
                    converged: false,
                    conflicting_rules: vec!["MD022".to_string(), "MD032".to_string()],
                    conflict_cycle: vec!["MD022".to_string(), "MD032".to_string()],
                    ..pass(substituted)
                })
            };
        let (path, result) = format_with("non-converged", text, &fixer);
        let conflict = result.expect_err("a non-converged pass is refused");
        assert!(conflict.reason.contains("converge"), "{conflict:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "nothing is written"
        );
    }

    #[test]
    fn a_pass_that_introduces_markdown_findings_is_refused() {
        let text = "# Title\n\nSome text\n";
        let substituted = "# Title\n\nSome text\n- item\n";
        let fixer = |_text: &str,
                     _path: &Path,
                     _native: lint::NativeFixScope,
                     _span: SpanOwnership| { Ok(pass(substituted)) };
        let (path, result) = format_with("new-markdown-findings", text, &fixer);
        let conflict = result.expect_err("new findings are refused");
        assert!(conflict.reason.contains("not clean"), "{conflict:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_pass_that_introduces_native_findings_is_refused() {
        let text = "---\nid: TEST-seam\ntitle: Seam\ntype: doc\n---\n\n# Seam\n\nBody.\n";
        // The pass introduces a dead markdown link — a nask-native finding
        // (MARKDOWN-LINK) the rumdl rule set does not carry.
        let substituted =
            "---\nid: TEST-seam\ntitle: Seam\ntype: doc\n---\n\n# Seam\n\nBody [lost](lost.md).\n";
        let fixer = |_text: &str,
                     _path: &Path,
                     _native: lint::NativeFixScope,
                     _span: SpanOwnership| { Ok(pass(substituted)) };
        let (path, result) = format_with("new-native-findings", text, &fixer);
        let conflict = result.expect_err("new native findings are refused");
        assert!(conflict.reason.contains("native findings"), "{conflict:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_pass_that_leaves_a_non_canonical_eof_is_refused() {
        let text = "# Title\n\nSome text\n";
        let substituted = "# Title\n\nSome text\n\n";
        let fixer = |_text: &str,
                     _path: &Path,
                     _native: lint::NativeFixScope,
                     _span: SpanOwnership| { Ok(pass(substituted)) };
        let (path, result) = format_with("eof-shape", text, &fixer);
        let conflict = result.expect_err("a non-canonical EOF is refused");
        assert!(conflict.reason.contains("trailing newline"), "{conflict:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    /// The byte-0 result check covers a registered target: a fix pass that
    /// would open the file with a frontmatter block is refused and nothing
    /// is written. A registered file carries no frontmatter, and no write
    /// surface may manufacture one for it.
    #[test]
    fn a_pass_that_gives_a_registered_file_a_frontmatter_block_is_refused() {
        let vault = scratch_vault("registered-frontmatter");
        let path = vault.root.join("README.md");
        let text = "# Readme\n\nBody.\n";
        std::fs::write(&path, text).unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            &config_path,
            format!("{config}managed_paths:\n  README.md: raw\n"),
        )
        .unwrap();

        let substituted = "---\ntitle: Readme\n---\n\n# Readme\n\nBody.\n";
        let fixer = |_text: &str,
                     _path: &Path,
                     _native: lint::NativeFixScope,
                     _span: SpanOwnership| { Ok(pass(substituted)) };
        let result = format_path(&vault, &path, &fixer);
        let conflict = result.expect_err("a byte-0 block on a registered file is refused");
        assert!(conflict.reason.contains("registered file"), "{conflict:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "nothing is written"
        );
    }

    /// A valid live issue with one MD032 violation, in its status
    /// directory.
    const ISSUE_REMOVED: &str = "---\nid: TEST-removed\ntitle: Removed issue\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nSome text\n- item\n";

    #[test]
    fn a_removal_under_the_entity_lock_wins_over_fmt() {
        let vault = scratch_vault("removal-wins");
        let path = vault.issues_dir().join("open").join("TEST-removed.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, ISSUE_REMOVED).unwrap();

        // Hold the per-entity lock the issue writers and deleters take
        // (`issue:<id>`): fmt must serialise on it, so a removal that
        // lands first is never undone by fmt's write.
        let lock = edit_batch::lock_issue(&vault, "TEST-removed").expect("entity lock");

        let thread_path = path.clone();
        let (done, completed) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = format_vault(
                &vault,
                std::slice::from_ref(&thread_path),
                &FmtOptions::default(),
            );
            done.send(()).ok();
            result
        });

        // While the entity lock is held, fmt must wait on it rather than
        // racing ahead into its write window.
        let ran_to_completion = completed
            .recv_timeout(std::time::Duration::from_secs(2))
            .is_ok();
        if ran_to_completion {
            let result = handle.join().expect("fmt thread");
            panic!(
                "fmt must serialise on the entity lock (it completed while the lock was held): \
                 {result:?}"
            );
        }

        // The removal lands first: fmt must see the file gone when it
        // proceeds and refuse, never resurrect it.
        std::fs::remove_file(&path).expect("remove the target under the lock");
        drop(lock);

        let report = handle.join().expect("fmt thread").expect("fmt run");
        assert_eq!(report.conflicts.len(), 1, "{report:?}");
        assert_eq!(report.written, 0, "{report:?}");
        assert!(!path.exists(), "the removal is never undone");
    }

    /// The formatter classifies a file exactly as the resolver does: ONE
    /// classifier, so fmt can never give a path a different kind (and a
    /// different protection contract) from the surface that reads and
    /// writes it. A frontmatter id alone is not a doc identity — the
    /// resolver requires a declared type — and a register entry is a doc
    /// the resolver names.
    #[test]
    fn classify_target_agrees_with_the_resolver() {
        let vault = scratch_vault("classify-agreement");

        let plain_id_only = vault.docs_dir().join("id-only.md");
        std::fs::write(
            &plain_id_only,
            "---\nid: NASK-aaaaaa\ntitle: No type\n---\n\n# No type\n\nbody\n",
        )
        .unwrap();

        let doc_path = vault.docs_dir().join("real-doc.md");
        std::fs::write(
            &doc_path,
            "---\nid: NASK-bbbbbb\ntype: doc\ntitle: Real\ncreated: now\nupdated: now\n---\n\n# Real\n\nbody\n",
        )
        .unwrap();

        let registered = vault.root.join("README.md");
        std::fs::write(&registered, "# Readme\n\nbody\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            &config_path,
            format!("{config}managed_paths:\n  README.md: raw\n"),
        )
        .unwrap();

        for path in [&plain_id_only, &doc_path, &registered] {
            let text = std::fs::read_to_string(path).unwrap();
            if path == &registered {
                // Pre-widening the resolver cannot name a bare root path;
                // the explicit input is the one both classify.
                let by_reference = crate::target::resolve(&vault, &path.display().to_string())
                    .expect("resolve the explicit path");
                let by_fmt = classify_target(&vault, path, &text).expect("fmt classify");
                assert_eq!(
                    by_fmt,
                    by_reference,
                    "fmt and the resolver must name one target for {}",
                    path.display()
                );
                continue;
            }
            let by_reference = crate::target::resolve(&vault, &path.display().to_string())
                .expect("resolve the explicit path");
            let by_fmt = classify_target(&vault, path, &text).expect("fmt classify");
            assert_eq!(
                by_fmt,
                by_reference,
                "fmt and the resolver must name one target for {}",
                path.display()
            );
        }
    }
}
