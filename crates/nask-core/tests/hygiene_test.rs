// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Scoped ignore-file hygiene tests: the legacy
//! root-section migration (byte-identity guard), the `[GITIGNORE]`
//! findings, and the report-only parent-exclusion guard.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::hygiene::{self, MigrationOutcome, ScopedWrite};
use nask_core::resources;
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-hygiene-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A vault with both content trees present (so init writes all three
/// scoped files).
fn vault_with_trees(name: &str) -> (PathBuf, Vault) {
    let dir = temp_dir(name);
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    let vault = Vault::init(&dir, "NASK").expect("init");
    (dir, vault)
}

/// The legacy root `.gitignore` bytes: `user` followed by
/// the two shipped root sections, separated exactly as the old writer
/// appended them (one blank line each).
fn legacy_root(user: &str) -> String {
    format!(
        "{user}\n{}\n{}",
        resources::VAULT_GITIGNORE_SECTION,
        resources::ARCHIVE_GITIGNORE_SECTION
    )
}

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

// ---------------------------------------------------------------------------
// Legacy root-section migration: byte-identical removal only.
// ---------------------------------------------------------------------------

#[test]
fn migration_removes_byte_identical_legacy_sections_and_keeps_user_bytes() {
    let (dir, vault) = vault_with_trees("migrate-identical");
    let root_ignore = dir.join(".gitignore");
    let user = "# user content\n/build\n";
    fs::write(&root_ignore, legacy_root(user)).unwrap();

    // Report mode flags both sections as fixable before the migration.
    let before = hygiene::findings(&vault).unwrap();
    assert_eq!(
        before.iter().filter(|f| f.fixable).count(),
        2,
        "both legacy sections must be flagged: {before:?}"
    );

    // Doctor order: scoped files first, then the migration.
    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    assert!(
        writes.iter().all(|n| n.outcome == ScopedWrite::Unchanged),
        "init already wrote the scoped files: {writes:?}"
    );
    let notes = hygiene::migrate_legacy_root_sections(&vault).unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes.iter().all(|n| n.outcome == MigrationOutcome::Removed),
        "{notes:?}"
    );

    // User bytes survive; both legacy sections are gone byte-for-byte.
    let after = fs::read_to_string(&root_ignore).unwrap();
    assert!(after.starts_with(user), "user bytes must survive:\n{after}");
    assert!(
        !after.contains(".nask/*"),
        "the legacy vault section must be removed:\n{after}"
    );
    assert!(
        !after.contains("issues/.archive/trash.jsonl"),
        "the legacy archive section must be removed:\n{after}"
    );
    assert!(
        hygiene::findings(&vault).unwrap().is_empty(),
        "post-migration findings must be empty"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn migration_leaves_edited_sections_untouched_and_reports_them() {
    let (dir, vault) = vault_with_trees("migrate-edited");
    let root_ignore = dir.join(".gitignore");
    let edited_vault_section = resources::VAULT_GITIGNORE_SECTION.replace(".nask/*", ".nask/**");
    let edited = legacy_root("# user content\n").replace(".nask/*", ".nask/**");
    fs::write(&root_ignore, &edited).unwrap();

    let notes = hygiene::migrate_legacy_root_sections(&vault).unwrap();
    assert_eq!(
        notes.iter().map(|n| n.outcome).collect::<Vec<_>>(),
        vec![MigrationOutcome::EditedKept, MigrationOutcome::Removed],
        "the edited vault section is kept; the identical archive section is removed: {notes:?}"
    );
    let after = fs::read_to_string(&root_ignore).unwrap();
    assert!(
        after.contains(&edited_vault_section),
        "an edited section is never rewritten:\n{after}"
    );
    assert!(
        !after.contains("issues/.archive/trash.jsonl"),
        "the byte-identical section is removed:\n{after}"
    );

    // The report names the edited section as a non-fixable finding.
    let findings = hygiene::findings(&vault).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| !f.fixable && f.detail.contains("edited")),
        "the edited section must be a report-only finding: {findings:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn migration_holds_back_when_scoped_coverage_is_missing() {
    let (dir, vault) = vault_with_trees("migrate-coverage");
    let root_ignore = dir.join(".gitignore");
    fs::write(&root_ignore, legacy_root("# user content\n")).unwrap();
    // The `.nask/.gitignore` coverage file is absent: the vault section
    // must be held back (order: write scoped, then migrate).
    fs::remove_file(dir.join(".nask/.gitignore")).unwrap();

    let notes = hygiene::migrate_legacy_root_sections(&vault).unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.outcome == MigrationOutcome::CoverageMissing),
        "the uncovered section must be held back: {notes:?}"
    );
    let after = fs::read_to_string(&root_ignore).unwrap();
    assert!(
        after.contains(
            nask_core::resources::VAULT_GITIGNORE_SECTION
                .lines()
                .next()
                .unwrap()
        ),
        "the held-back section stays in place:\n{after}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn migration_is_a_no_op_without_a_root_gitignore() {
    let (dir, vault) = vault_with_trees("migrate-absent");
    let notes = hygiene::migrate_legacy_root_sections(&vault).unwrap();
    assert!(
        notes.iter().all(|n| n.outcome == MigrationOutcome::Absent),
        "{notes:?}"
    );
    assert!(!dir.join(".gitignore").exists());
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Marker-edited legacy sections: an edit to the marker
// line itself must still be reported (report-only, never touched) when a
// shipped pattern line survives — the repo's own archive block is exactly
// this case.
// ---------------------------------------------------------------------------

#[test]
fn findings_report_a_marker_edited_legacy_section_without_touching_it() {
    let (dir, vault) = vault_with_trees("marker-edited");
    let root_ignore = dir.join(".gitignore");
    let repo_block = "# Nask issue archive (legacy marker): closed.jsonl stays tracked for\n\
                      # git-diffable history; trash.jsonl is an ephemeral soft-delete log.\n\
                      /issues/.archive/trash.jsonl\n";
    fs::write(&root_ignore, repo_block).unwrap();

    let findings = hygiene::findings(&vault).unwrap();
    let finding = findings
        .iter()
        .find(|f| f.path == root_ignore)
        .unwrap_or_else(|| panic!("the marker-edited section must be reported: {findings:?}"));
    assert!(!finding.fixable, "{findings:?}");
    assert!(
        finding.detail.contains("archive") && finding.detail.contains("edited"),
        "{finding:?}"
    );

    // Migration reports it and leaves the bytes untouched.
    let notes = hygiene::migrate_legacy_root_sections(&vault).unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.label.contains("archive") && n.outcome == MigrationOutcome::EditedKept),
        "{notes:?}"
    );
    assert_eq!(fs::read_to_string(&root_ignore).unwrap(), repo_block);

    // An edited marker on the vault section (a surviving `.nask/*`
    // pattern) is reported too.
    let vault_block = "# my nask rules\n.nask/*\n";
    fs::write(&root_ignore, vault_block).unwrap();
    let findings = hygiene::findings(&vault).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.path == root_ignore && !f.fixable && f.detail.contains("vault config")),
        "{findings:?}"
    );
    assert_eq!(fs::read_to_string(&root_ignore).unwrap(), vault_block);
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `[GITIGNORE]` findings: scoped-file state and the reconcile write.
// ---------------------------------------------------------------------------

#[test]
fn findings_flag_a_missing_scoped_file_and_reconcile_repairs_it() {
    let (dir, vault) = vault_with_trees("findings-missing");
    assert!(
        hygiene::findings(&vault).unwrap().is_empty(),
        "a fresh init leaves no findings"
    );

    fs::remove_file(dir.join("docs/.gitignore")).unwrap();
    let findings = hygiene::findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(
        findings[0].path.ends_with("docs/.gitignore"),
        "{findings:?}"
    );
    assert!(findings[0].fixable, "{findings:?}");

    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    assert!(
        writes
            .iter()
            .any(|n| n.path.ends_with("docs/.gitignore") && n.outcome == ScopedWrite::Created),
        "{writes:?}"
    );
    assert_eq!(
        hygiene::findings(&vault).unwrap(),
        [] as [nask_core::hygiene::HygieneFinding; 0]
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn findings_flag_a_scoped_file_without_the_nask_section() {
    let (dir, vault) = vault_with_trees("findings-incomplete");
    let docs_ignore = dir.join("docs/.gitignore");
    fs::write(&docs_ignore, "# user only\n").unwrap();

    let findings = hygiene::findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(
        findings[0].fixable && findings[0].path == docs_ignore,
        "{findings:?}"
    );

    // Reconcile appends the section after the user bytes.
    hygiene::write_scoped_ignores(&vault).unwrap();
    let merged = fs::read_to_string(&docs_ignore).unwrap();
    assert!(merged.starts_with("# user only\n"), "{merged}");
    assert!(
        merged.ends_with(resources::SCOPED_DOCS_GITIGNORE),
        "{merged}"
    );
    assert_eq!(
        hygiene::findings(&vault).unwrap(),
        [] as [nask_core::hygiene::HygieneFinding; 0]
    );
    fs::remove_dir_all(&dir).ok();
}

/// The `.nask/.gitignore` section written by earlier nask releases: the
/// shipped section before the parked-index pattern was added.
const STALE_NASK_SECTION: &str = "\
# Nask derived state: index cache, operation locks and stale schema copies\n\
# stay local. Tracked alongside this file: nask.yaml (config) + templates/**.\n\
/index/\n\
/locks/\n\
/schema.yaml\n";

#[test]
fn shipped_nask_section_ignores_parked_index_siblings() {
    assert!(
        resources::SCOPED_NASK_GITIGNORE
            .lines()
            .any(|line| line == "/index-trash-*/"),
        "the shipped nask section must carry the parked-sibling pattern:\n{}",
        resources::SCOPED_NASK_GITIGNORE
    );
}

#[test]
fn user_line_appended_directly_after_a_current_section_is_preserved() {
    let (dir, vault) = vault_with_trees("append-direct-current");
    let nask_ignore = dir.join(".nask/.gitignore");
    let file = format!("{}/my-rule\n", resources::SCOPED_NASK_GITIGNORE);
    fs::write(&nask_ignore, &file).unwrap();

    assert!(
        hygiene::findings(&vault).unwrap().is_empty(),
        "a user line after the current section is not section drift"
    );
    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    assert!(
        writes
            .iter()
            .all(|note| note.outcome == ScopedWrite::Unchanged),
        "{writes:?}"
    );
    assert_eq!(fs::read_to_string(&nask_ignore).unwrap(), file);

    // Re-init shares the writer and must leave the appended line alone.
    Vault::init(&dir, "NASK").expect("re-init");
    assert_eq!(fs::read_to_string(&nask_ignore).unwrap(), file);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn stale_section_replacement_preserves_a_user_line_appended_directly() {
    let (dir, vault) = vault_with_trees("append-direct-stale");
    let nask_ignore = dir.join(".nask/.gitignore");
    let file = format!("{STALE_NASK_SECTION}/my-rule\n");
    fs::write(&nask_ignore, &file).unwrap();

    let findings = hygiene::findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].fixable && findings[0].detail.contains("differs"));

    let expected = format!("{}/my-rule\n", resources::SCOPED_NASK_GITIGNORE);
    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    let note = writes
        .iter()
        .find(|note| note.path == nask_ignore)
        .expect("nask note");
    assert_eq!(note.outcome, ScopedWrite::Replaced, "{writes:?}");
    assert_eq!(
        fs::read_to_string(&nask_ignore).unwrap(),
        expected,
        "the stale section is replaced and the appended user line survives"
    );
    assert_eq!(
        hygiene::findings(&vault).unwrap(),
        [] as [nask_core::hygiene::HygieneFinding; 0],
        "the replaced section is current"
    );
    let second = hygiene::write_scoped_ignores(&vault).unwrap();
    assert!(
        second
            .iter()
            .all(|note| note.outcome == ScopedWrite::Unchanged),
        "{second:?}"
    );
    assert_eq!(fs::read_to_string(&nask_ignore).unwrap(), expected);

    // Re-init on a stale section replaces the section and keeps the line.
    fs::write(&nask_ignore, &file).unwrap();
    Vault::init(&dir, "NASK").expect("re-init");
    assert_eq!(fs::read_to_string(&nask_ignore).unwrap(), expected);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn stale_scoped_section_is_reported_and_reconciled_in_place() {
    let (dir, vault) = vault_with_trees("stale-section");
    assert_ne!(
        STALE_NASK_SECTION,
        resources::SCOPED_NASK_GITIGNORE,
        "the fixture must differ from the shipped section"
    );
    let nask_ignore = dir.join(".nask/.gitignore");
    let user_before = "# user patterns\n/scratch\n";
    let user_after = "# trailing user block\n/other\n";
    let stale_file = format!("{user_before}\n{STALE_NASK_SECTION}\n{user_after}");
    fs::write(&nask_ignore, &stale_file).unwrap();

    let findings = hygiene::findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].path, nask_ignore);
    assert!(findings[0].fixable, "{findings:?}");
    assert!(findings[0].detail.contains("differs"), "{findings:?}");

    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    let note = writes
        .iter()
        .find(|note| note.path == nask_ignore)
        .expect("nask note");
    assert_eq!(note.outcome, ScopedWrite::Replaced, "{writes:?}");
    let expected = format!(
        "{user_before}\n{}\n{user_after}",
        resources::SCOPED_NASK_GITIGNORE
    );
    assert_eq!(fs::read_to_string(&nask_ignore).unwrap(), expected);

    assert!(
        hygiene::findings(&vault).unwrap().is_empty(),
        "the replaced section is current"
    );
    let second = hygiene::write_scoped_ignores(&vault).unwrap();
    assert!(
        second
            .iter()
            .all(|note| note.outcome == ScopedWrite::Unchanged),
        "a second reconcile must be a no-op on the block: {second:?}"
    );
    assert_eq!(fs::read_to_string(&nask_ignore).unwrap(), expected);
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Read-error safety: a scoped file that cannot be read is
// never rewritten — the writer skips it with a typed outcome, and the
// report keeps the non-fixable verdict.
// ---------------------------------------------------------------------------

#[test]
fn writer_skips_a_non_utf8_scoped_file_without_clobbering_it() {
    let (dir, vault) = vault_with_trees("non-utf8");
    let docs_ignore = dir.join("docs/.gitignore");
    let user_bytes: &[u8] = b"# caf\xe9 user bytes stay\n";
    fs::write(&docs_ignore, user_bytes).unwrap();
    // A read failure is per-file, not an abort: the sibling target still
    // reconciles.
    fs::remove_file(dir.join("issues/.gitignore")).unwrap();

    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    let docs_note = writes
        .iter()
        .find(|n| n.path == docs_ignore)
        .expect("docs note");
    assert!(
        matches!(&docs_note.outcome, ScopedWrite::Unreadable(_)),
        "{writes:?}"
    );
    let issues_note = writes
        .iter()
        .find(|n| n.path.ends_with("issues/.gitignore"))
        .expect("issues note");
    assert_eq!(issues_note.outcome, ScopedWrite::Created, "{writes:?}");
    assert_eq!(
        fs::read(&docs_ignore).unwrap(),
        user_bytes,
        "bytes that could not be read must never be rewritten"
    );

    let findings = hygiene::findings(&vault).unwrap();
    let finding = findings
        .iter()
        .find(|f| f.path == docs_ignore)
        .expect("unreadable finding");
    assert!(!finding.fixable, "{finding:?}");
    assert!(finding.detail.contains("cannot be read"), "{finding:?}");
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn writer_skips_an_unreadable_scoped_file_without_clobbering_it() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, vault) = vault_with_trees("unreadable");
    let docs_ignore = dir.join("docs/.gitignore");
    let original = b"# user patterns\n/scratch\n".to_vec();
    fs::write(&docs_ignore, &original).unwrap();
    fs::set_permissions(&docs_ignore, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_to_string(&docs_ignore).is_ok() {
        // Read-bypassing privileges (e.g. root): the permission probe
        // cannot fail here — restore and skip.
        fs::set_permissions(&docs_ignore, fs::Permissions::from_mode(0o644)).unwrap();
        eprintln!("running with read-bypassing privileges — skipping unreadable-file semantics");
        fs::remove_dir_all(&dir).ok();
        return;
    }

    let writes = hygiene::write_scoped_ignores(&vault).unwrap();
    let note = writes
        .iter()
        .find(|n| n.path == docs_ignore)
        .expect("docs note");
    assert!(
        matches!(&note.outcome, ScopedWrite::Unreadable(_)),
        "{writes:?}"
    );
    fs::set_permissions(&docs_ignore, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(fs::read(&docs_ignore).unwrap(), original);
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Parent-exclusion guard: report-only; the parent file is
// user-owned and never rewritten.
// ---------------------------------------------------------------------------

#[test]
fn guard_reports_a_parent_exclusion_hiding_a_scoped_file() {
    if !git_available() {
        eprintln!("git unavailable — skipping parent-exclusion guard");
        return;
    }
    let (dir, vault) = vault_with_trees("guard-hide");
    let status = std::process::Command::new("git")
        .current_dir(&dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(status.success());

    // Scoped-only: no parent exclusion, no findings.
    assert_eq!(
        hygiene::findings(&vault).unwrap(),
        [] as [nask_core::hygiene::HygieneFinding; 0]
    );

    // A user-owned root `.nask/` directory rule hides the scoped file.
    // Report-only.
    let root_ignore = dir.join(".gitignore");
    fs::write(&root_ignore, ".nask/\n").unwrap();
    let findings = hygiene::findings(&vault).unwrap();
    let hidden = findings
        .iter()
        .find(|f| f.path.ends_with(".nask/.gitignore"))
        .unwrap_or_else(|| panic!("the hidden scoped file must be reported: {findings:?}"));
    assert!(!hidden.fixable, "{findings:?}");
    assert!(
        hidden.detail.contains(".nask/"),
        "the detail must name the offending pattern: {}",
        hidden.detail
    );
    assert!(
        !hidden.detail.contains('\t'),
        "the detail drops the verdict line's trailing pathname: {}",
        hidden.detail
    );

    // The migration never touches a user-owned rule, and the root file
    // stays byte-identical after a reconcile pass.
    let before = fs::read_to_string(&root_ignore).unwrap();
    hygiene::write_scoped_ignores(&vault).unwrap();
    let notes = hygiene::migrate_legacy_root_sections(&vault).unwrap();
    assert!(
        notes.iter().all(|n| n.outcome == MigrationOutcome::Absent),
        "{notes:?}"
    );
    assert_eq!(fs::read_to_string(&root_ignore).unwrap(), before);
    assert!(
        hygiene::findings(&vault)
            .unwrap()
            .iter()
            .any(|f| f.path.ends_with(".nask/.gitignore") && !f.fixable),
        "the hide finding persists (report-only)"
    );
    fs::remove_dir_all(&dir).ok();
}
